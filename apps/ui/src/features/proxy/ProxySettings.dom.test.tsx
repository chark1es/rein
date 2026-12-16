// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { ensureNamespaces } from "@/lib/i18n";
import { ProxySettings } from "./ProxySettings";
import { resetProxyStoreForTests } from "./proxyStore";

vi.mock("@/lib/store/appStore", () => ({
  useApp: (select: (state: unknown) => unknown) =>
    select({ connection: { status: "offline" }, threads: {} }),
}));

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
