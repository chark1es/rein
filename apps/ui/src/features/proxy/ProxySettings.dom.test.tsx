// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { ProxySettings } from "./ProxySettings";
import { resetProxyStoreForTests } from "./proxyStore";

// One computer, in front: Settings → Providers draws a section per computer
// (ADR-159). Its reads never answer, so the profiles below stay as set.
const client = vi.hoisted(() => ({
  request: () => new Promise(() => undefined),
  onReady: () => () => undefined,
  onStatus: () => () => undefined,
}));

vi.mock("@/lib/store/appStore", () => {
  const state = {
    connection: { status: "online" },
    focus: "local",
    machines: {},
    threads: {},
    elsewhere: {},
  };
  return {
    useApp: (select: (value: unknown) => unknown) => select(state),
    getState: () => state,
    getClient: () => client,
    clientFor: () => client,
    onClientChange: () => () => undefined,
    connectedMachines: () => ["local"],
    sliceFor: () => state,
    pushToast: vi.fn(),
  };
});

afterEach(() => {
  cleanup();
  resetProxyStoreForTests();
});

it("explains shared sign-ins and announces which harness file prevented a save", async () => {
  await ensureNamespaces(["settings", "common"]);
  resetProxyStoreForTests({
    profiles: [
      {
        id: "proxy_a",
        name: "Home",
        base_url: "https://proxy.example",
        default: true,
        has_management_key: false,
        has_api_key: true,
        access_keys: [],
        harnesses: [
          {
            harness: "codex",
            config_path: "~/.codex/auth.json · ~/.codex/config.toml",
            enabled: false,
            verified: true,
            note: null,
            preview: [],
          },
        ],
        capabilities: null,
      },
    ],
    saveError: {
      code: "internal",
      message: "Codex routing failed because rein cannot read auth.json.",
      hint: "Check the file format and permissions on this computer, then try again.",
    },
  });
  render(<ProxySettings />);
  expect(screen.getByText(/restore the previous sign-in/)).toBeTruthy();
  const paths = screen.getByTitle("~/.codex/auth.json · ~/.codex/config.toml");
  expect(Array.from(paths.children, (part) => part.textContent)).toEqual([
    "~/.codex/auth.json",
    "~/.codex/config.toml",
  ]);
  const alert = screen.getByRole("alert");
  expect(alert.textContent).toContain("Codex");
  expect(alert.textContent).toContain("auth.json");
  expect(alert.textContent).toContain("permissions");
});

it("keeps Probe and Apply off until this computer's own profiles are read", async () => {
  await ensureNamespaces(["settings", "common"]);
  const home = {
    id: "proxy_a",
    name: "Home",
    base_url: "https://proxy.example",
    default: true,
    has_management_key: false,
    has_api_key: true,
    access_keys: [],
    harnesses: [
      {
        harness: "codex" as const,
        config_path: "~/.codex/config.toml",
        enabled: true,
        verified: true,
        note: null,
        preview: [],
      },
    ],
    capabilities: null,
  };
  // The last read of this computer failed: nothing may be sent for its profile.
  resetProxyStoreForTests({
    profiles: [home],
    loaded: true,
    error: { code: "internal", message: "proxy unreadable", hint: null },
    overridesDirty: { proxy_a: true },
  });
  const view = render(<ProxySettings />);
  expect(screen.getByRole("button", { name: "Probe" }).hasAttribute("disabled")).toBe(true);
  expect(screen.getByRole("button", { name: "Apply and restart" }).hasAttribute("disabled")).toBe(
    true,
  );
  view.unmount();
  // Read again, successfully: both work.
  resetProxyStoreForTests({
    profiles: [home],
    loaded: true,
    profilesRead: true,
    overridesDirty: { proxy_a: true },
  });
  render(<ProxySettings />);
  expect(screen.getByRole("button", { name: "Probe" }).hasAttribute("disabled")).toBe(false);
  expect(screen.getByRole("button", { name: "Apply and restart" }).hasAttribute("disabled")).toBe(
    false,
  );
});
