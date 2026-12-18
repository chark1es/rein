// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const toasts = vi.hoisted(() => ({ pushed: [] as Array<{ title: string }> }));
vi.mock("@/lib/toast", () => ({
  pushToast: (input: { title: string }) => {
    toasts.pushed.push(input);
    return "toast";
  },
}));

import { renderCrashCount, resetRenderHealthForTests } from "@/lib/renderHealth";

import {
  AppErrorBoundary,
  appReload,
  errorDetails,
  RegionBoundary,
  resetHiddenToastsForTests,
} from "./ErrorBoundaries";

const broken = { on: true };
function Fragile({ label }: { label: string }) {
  if (broken.on) throw new Error(`${label} broke`);
  return <p>{label} works</p>;
}

function Host() {
  const [key, setKey] = useState("a");
  return (
    <>
      <button type="button" onClick={() => setKey("b")}>
        elsewhere
      </button>
      <RegionBoundary region="main" resetKey={key}>
        <Fragile label="main" />
      </RegionBoundary>
    </>
  );
}

beforeEach(() => {
  broken.on = true;
  toasts.pushed = [];
  resetHiddenToastsForTests();
  vi.spyOn(console, "error").mockImplementation(() => {});
});
afterEach(() => {
  cleanup();
  resetRenderHealthForTests();
  vi.restoreAllMocks();
});

describe("AppErrorBoundary", () => {
  it("shows a way back instead of a blank window, with no providers or store", () => {
    render(
      <AppErrorBoundary>
        <Fragile label="shell" />
      </AppErrorBoundary>,
    );
    expect(screen.getByRole("alert").textContent).toContain("rein hit a problem");
    expect(screen.getByRole("button", { name: "Reload" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Copy details" })).toBeTruthy();
    expect(renderCrashCount()).toBe(1);
  });

  it("draws the app again on Try again, and reloads on Reload", () => {
    const reload = vi.spyOn(appReload, "run").mockImplementation(() => {});
    render(
      <AppErrorBoundary>
        <Fragile label="shell" />
      </AppErrorBoundary>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Reload" }));
    expect(reload).toHaveBeenCalledTimes(1);
    broken.on = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(screen.getByText("shell works")).toBeTruthy();
  });
});

/** A hidden region that fails again on every navigation. */
function Looping() {
  const [key, setKey] = useState(0);
  return (
    <>
      <button type="button" onClick={() => setKey((value) => value + 1)}>
        navigate
      </button>
      <RegionBoundary region="banners" resetKey={key} fallback="hidden">
        <Fragile label="banner" />
      </RegionBoundary>
    </>
  );
}

describe("Copy details on the app fallback", () => {
  it("confirms in place, since the app fallback has no toaster", async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(
      <AppErrorBoundary>
        <Fragile label="shell" />
      </AppErrorBoundary>,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Copy details" }));
    });
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Details copied" })).toBeTruthy();
    expect(toasts.pushed).toHaveLength(0);
  });

  it("shows the details as selectable text when there is no clipboard", async () => {
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
    render(
      <AppErrorBoundary>
        <Fragile label="shell" />
      </AppErrorBoundary>,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Copy details" }));
    });
    const details = document.querySelector("[data-crash-details] pre");
    expect(details?.textContent).toContain("where: app");
    expect(details?.textContent).toContain("shell broke");
  });

  it("shows the details when the clipboard refuses", async () => {
    const writeText = vi.fn(async () => {
      throw new Error("denied");
    });
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(
      <AppErrorBoundary>
        <Fragile label="shell" />
      </AppErrorBoundary>,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Copy details" }));
    });
    expect(document.querySelector("[data-crash-details] pre")?.textContent).toContain(
      "shell broke",
    );
  });
});

describe("RegionBoundary", () => {
  it("toasts a crash-looping hidden region once, not on every reset", () => {
    render(<Looping />);
    fireEvent.click(screen.getByText("navigate"));
    fireEvent.click(screen.getByText("navigate"));
    expect(renderCrashCount()).toBe(3);
    expect(toasts.pushed).toHaveLength(1);
  });

  it("keeps a failure inside its region", () => {
    render(
      <>
        <RegionBoundary region="sidebar">
          <Fragile label="sidebar" />
        </RegionBoundary>
        <p>the conversation</p>
      </>,
    );
    expect(document.querySelector('[data-region-failed="sidebar"]')).not.toBeNull();
    expect(screen.getByText("the conversation")).toBeTruthy();
    expect(renderCrashCount()).toBe(1);
  });

  it("tries again when its reset key changes", () => {
    render(<Host />);
    expect(document.querySelector('[data-region-failed="main"]')).not.toBeNull();
    broken.on = false;
    fireEvent.click(screen.getByText("elsewhere"));
    expect(screen.getByText("main works")).toBeTruthy();
  });

  it("hides an overlay that failed, says so once, and lets its owner close it", () => {
    const onFail = vi.fn();
    const { container } = render(
      <RegionBoundary region="command-palette" fallback="hidden" onFail={onFail}>
        <Fragile label="palette" />
      </RegionBoundary>,
    );
    expect(container.innerHTML).toBe("");
    expect(toasts.pushed).toHaveLength(1);
    expect(onFail).toHaveBeenCalledTimes(1);
  });

  it("copies what a bug report needs", async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(
      <RegionBoundary region="panel">
        <Fragile label="panel" />
      </RegionBoundary>,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Copy details" }));
    });
    expect(writeText).toHaveBeenCalledTimes(1);
    const text = String((writeText.mock.calls[0] as unknown[])[0]);
    expect(text).toContain("where: panel");
    expect(text).toContain("panel broke");
  });
});

describe("errorDetails", () => {
  it("names where and what, without anything from the page's data", () => {
    const text = errorDetails(new TypeError("x is undefined"), "sidebar", "\n    at Sidebar");
    expect(text).toMatch(/^where: sidebar\nerror: TypeError: x is undefined/);
    expect(text).toContain("component stack:");
  });
});
