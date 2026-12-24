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
  it("announces the load from outside the busy region", () => {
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
    expect(status?.closest('[aria-busy="true"]')).toBeNull();
    expect(container.querySelector('[aria-busy="true"]')).toBeTruthy();
  });
});
