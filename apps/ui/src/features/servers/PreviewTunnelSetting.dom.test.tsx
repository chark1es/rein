// @vitest-environment jsdom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import { ensureNamespaces } from "@/lib/i18n";
import { PreviewTunnelSetting } from "./PreviewTunnelSetting";

const client = vi.hoisted(() => {
  const ready = new Set<() => void>();
  return {
    localServers: false,
    ready,
    onReady: (listener: () => void) => {
      ready.add(listener);
      return () => ready.delete(listener);
    },
    onStatus: () => () => undefined,
    request: async () => ({
      type: "preview_tunnel_settings",
      settings: { enabled: true },
      editable: true,
    }),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  onClientChange: () => () => undefined,
}));

// The setting renders inside the lazily loaded Settings pane, whose loader
// awaits these before its first frame. Without them the words arrive whenever
// the `settings` catalogue's import lands, which can be after the assertion.
await ensureNamespaces(PANE_NAMESPACES.settings);

describe("PreviewTunnelSetting", () => {
  it("appears once the daemon's hello says it tunnels, without leaving the page", async () => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    const container = document.createElement("div");
    const root = createRoot(container);
    act(() => root.render(<PreviewTunnelSetting />));
    // Mounted before the handshake: nothing to show yet.
    expect(container.textContent).toBe("");
    client.localServers = true;
    await act(async () => {
      for (const listener of [...client.ready]) listener();
    });
    expect(container.textContent).toContain("Preview tunnel");
    expect(container.querySelector("[role=switch]")).not.toBeNull();
    act(() => root.unmount());
  });
});
