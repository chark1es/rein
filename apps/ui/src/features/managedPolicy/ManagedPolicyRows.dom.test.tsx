// @vitest-environment jsdom

import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { ManagedPolicySummary } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";

const app = vi.hoisted(() => ({
  state: { managedPolicy: null as ManagedPolicySummary | null },
}));
vi.mock("@/lib/store/appStore", () => ({
  useApp: <T,>(selector: (state: typeof app.state) => T) => selector(app.state),
}));

import { ManagedPolicyRows } from "./ManagedPolicyRows";

await ensureNamespaces(["settings"]);

beforeEach(async () => {
  await setLocalePreference("en");
});

afterEach(() => {
  cleanup();
  app.state.managedPolicy = null;
});

it("shows nothing on a computer nobody manages", () => {
  const { container } = render(<ManagedPolicyRows />);
  expect(container.childElementCount).toBe(0);
});

it("names the administrator, the locked settings and the agents that run", () => {
  app.state.managedPolicy = {
    organization: "Example Corp",
    support_url: "https://it.example/rein",
    locked_settings: ["network.access", "threads.moves"],
    allowed_harnesses: ["claude_code"],
    user_agents: false,
    managed_agents: [],
  };
  render(<ManagedPolicyRows />);
  expect(screen.getByText("Managed by Example Corp")).toBeTruthy();
  expect(screen.getByText("network.access and threads.moves")).toBeTruthy();
  expect(screen.getByText("Claude Code")).toBeTruthy();
  expect(screen.getByText("You can't add ACP agents on this computer.")).toBeTruthy();
  expect(screen.getByRole("link").getAttribute("href")).toBe("https://it.example/rein");
});

it("explains managed programs and a stable mirror even without a managed update mode", () => {
  app.state.managedPolicy = {
    organization: "Example Corp",
    locked_settings: [],
    user_agents: true,
    managed_agents: ["review"],
    managed_harnesses: ["claude_code"],
    managed_feed: true,
    stable_only: true,
  };
  render(<ManagedPolicyRows />);
  expect(screen.getByText("Claude Code and review")).toBeTruthy();
  expect(screen.getByText("Updates come from your organization.")).toBeTruthy();
  expect(screen.getByText("Only stable releases can be installed.")).toBeTruthy();
});
