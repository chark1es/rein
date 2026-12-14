// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { remoteStore } from "./remoteStore";
import { LiveHostsForm } from "./SettingsRemote";

await ensureNamespaces(["settings"]);

beforeAll(installPopupStubs);
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("Settings → Hosts while the host list loads", () => {
  it("announces the load from outside the busy table, not from a hidden table row", () => {
    vi.useFakeTimers();
    remoteStore.setState({ ...remoteStore.getState(), phase: "loading" });
    const { container } = render(<LiveHostsForm />);
    act(() => {
      vi.advanceTimersByTime(200);
    });
    const status = screen
      .getAllByRole("status")
      .find((element) => element.textContent === "Loading hosts…");
    expect(status).toBeTruthy();
    expect(status?.closest("table")).toBeNull();
    expect(status?.closest('[aria-busy="true"]')).toBeNull();
    const busyTable = container.querySelector('table[aria-busy="true"]');
    expect(busyTable?.querySelectorAll("tbody tr.q-skel-wait").length).toBeGreaterThan(0);
    expect(busyTable?.querySelector("tr.sr-only")).toBeNull();
  });
});
