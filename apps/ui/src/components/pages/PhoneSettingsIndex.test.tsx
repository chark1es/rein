// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => ({ memory: { supported: false } }));

vi.mock("@/lib/store/appStore", () => ({ navigate: vi.fn() }));
// The picker itself is covered with the Settings page (settingsPageScope).
vi.mock("@/features/settingsScope/SettingsScopeBar", () => ({
  SettingsScopeBar: () => <div data-testid="scope-bar" />,
}));
vi.mock("@/features/memory/store", () => ({
  useMemory: (selector: (state: unknown) => unknown) => selector(mock.memory),
}));

import "@/lib/i18n";
import { navigate } from "@/lib/store/appStore";

import { PhoneSettingsIndex } from "./PhoneSettingsIndex";

await ensureNamespaces(["settings"]);

afterEach(() => {
  cleanup();
  mock.memory.supported = false;
  vi.mocked(navigate).mockClear();
});

function rowNames(): string[] {
  return screen.getAllByRole("button").map((row) => row.textContent ?? "");
}

describe("Phone Settings list", () => {
  it("lists every settings page in groups, leaving Hosts to its own tab", () => {
    render(<PhoneSettingsIndex />);
    expect(screen.getByRole("heading", { level: 1, name: "Settings" })).toBeTruthy();
    expect(screen.getByTestId("scope-bar")).toBeTruthy();
    expect(rowNames()).toEqual([
      "General",
      "Appearance",
      "Notifications",
      "Chat",
      "Voice",
      "Shortcuts",
      "Threads",
      "Scheduled tasks",
      "Source control",
      "Harnesses",
      "Worktrees",
      "Projects",
      "Providers",
      "Auto-resume",
      "Forges",
      "Instructions",
      "Sync",
      "Secrets",
      "Labs",
      "MCP servers",
      "Skills",
      "Account & relay",
      "Sharing & access",
    ]);
    const tools = screen.getByRole("region", { name: "Tools" });
    expect(within(tools).getAllByRole("button")).toHaveLength(2);
  });

  it("shows Memory only on a daemon that has it", () => {
    mock.memory.supported = true;
    render(<PhoneSettingsIndex />);
    expect(screen.getByRole("button", { name: "Memory" })).toBeTruthy();
  });

  it("opens the page a row names", () => {
    render(<PhoneSettingsIndex />);
    fireEvent.click(screen.getByRole("button", { name: "Appearance" }));
    fireEvent.click(screen.getByRole("button", { name: "Projects" }));
    fireEvent.click(screen.getByRole("button", { name: "Skills" }));
    expect(vi.mocked(navigate).mock.calls.map(([route]) => route)).toEqual([
      { kind: "placeholder", surface: "settings", path: "/settings/appearance" },
      { kind: "placeholder", surface: "settings", path: "/settings/projects" },
      { kind: "placeholder", surface: "library", path: "/library/skills" },
    ]);
  });
});
