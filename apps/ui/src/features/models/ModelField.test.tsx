// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { HarnessModelCatalog } from "@/gen";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: () => () => undefined,
  store: { getState: () => ({ connection: { status: "online" } }), subscribe: () => () => {} },
}));

vi.mock("@/features/proxy/proxyStore", () => ({
  useProxy: (selector: (value: unknown) => unknown) =>
    selector({ profiles: [{ id: "proxy_a", name: "Home proxy" }] }),
}));

import { ModelStatus } from "./ModelField";
import { applyCatalog, resetModelStoreForTests } from "./modelStore";

function catalog(overrides: Partial<HarnessModelCatalog> = {}): HarnessModelCatalog {
  return {
    harness: "codex",
    status: "ready",
    models: [
      { id: "model-b", display_name: "Model B", description: null, is_default: false, efforts: [] },
      { id: "model-c", display_name: "Model C", description: null, is_default: true, efforts: [] },
    ],
    source: { kind: "harness" },
    fetched_at: "2026-11-28T00:00:00.000Z",
    error: null,
    refreshing: false,
    revision: 1,
    ...overrides,
  };
}

function status(quietWhileDetecting = false) {
  return render(
    <ModelStatus harness="codex" name="Codex" quietWhileDetecting={quietWhileDetecting} />,
  );
}

describe("ModelStatus", () => {
  beforeEach(() => {
    request.mockReset();
    request.mockResolvedValue({ type: "harness_models", catalogs: [], models: [] });
    resetModelStoreForTests({ loaded: true });
  });

  afterEach(cleanup);

  it("shows a placeholder bar while nothing is known, and says so only to assistive tech", async () => {
    status();
    const announcement = screen.getByRole("status");
    // Empty at first: a fast read announces nothing (ADR-072).
    expect(announcement.textContent).toBe("");
    expect(announcement.className).toContain("sr-only");
    expect(document.querySelector('[aria-busy="true"] [data-slot="skeleton"]')).not.toBeNull();
    await waitFor(() => expect(announcement.textContent).toBe("Detecting Codex models…"));
    const visible = document.body.cloneNode(true) as HTMLElement;
    for (const node of visible.querySelectorAll(".sr-only")) node.remove();
    expect(visible.textContent).not.toMatch(/Detecting/);
    expect(visible.textContent).toContain("Refresh");
  });

  it("keeps Refresh's own label on a first read, busy but not saying Detecting", () => {
    act(() => applyCatalog(catalog({ status: "detecting", models: [], refreshing: true })));
    status(true);
    const button = screen.getByRole("button", { name: "Refresh Codex models" });
    expect(button.getAttribute("aria-busy")).toBe("true");
    expect(button.textContent).toBe("Refresh");
    expect(document.body.textContent).not.toMatch(/Detecting/);
  });

  it("says Detecting on a re-read of a list that is already shown", () => {
    act(() => applyCatalog(catalog({ refreshing: true })));
    status();
    const button = screen.getByRole("button", { name: "Refresh Codex models" });
    expect(button.getAttribute("aria-busy")).toBe("true");
    expect(button.textContent).toBe("Detecting…");
  });

  it("leaves the first read to a skeleton when asked", () => {
    status(true);
    expect(screen.queryByRole("status")).toBeNull();
    // Refresh stays.
    expect(screen.getByRole("button", { name: "Refresh Codex models" })).toBeTruthy();
  });

  it("counts the models once the list is in", () => {
    act(() => applyCatalog(catalog()));
    status();
    expect(screen.getByRole("status").textContent).toBe("2 models from Codex.");
  });

  it("shows a failure, and keeps saying the last list is still there", () => {
    act(() => applyCatalog(catalog({ status: "error", error: "signed out", models: [] })));
    status();
    expect(screen.getByRole("alert").textContent).toContain(
      "Couldn't list Codex models: signed out",
    );
    expect(screen.getByRole("alert").textContent).toContain("You can still type a model id.");
    cleanup();
    act(() => applyCatalog(catalog({ status: "error", error: "signed out", revision: 2 })));
    status();
    expect(screen.getByRole("alert").textContent).toBe(
      "Showing the last list. Detection failed: signed out",
    );
  });

  it("names the proxy a routed list comes from", () => {
    act(() =>
      applyCatalog(catalog({ source: { kind: "proxy", profile_id: "proxy_a" }, revision: 3 })),
    );
    status();
    expect(screen.getByText("Routed through Home proxy.")).toBeTruthy();
  });

  it("asks the daemon to detect again, even while a refresh is running", async () => {
    act(() => applyCatalog(catalog({ refreshing: true })));
    status();
    const button = screen.getByRole("button", { name: "Refresh Codex models" });
    expect((button as HTMLButtonElement).disabled).toBe(false);
    await act(async () => {
      fireEvent.click(button);
    });
    expect(request).toHaveBeenCalledWith({
      type: "list_harness_models",
      host: null,
      refresh: true,
      harness: "codex",
    });
  });
});
