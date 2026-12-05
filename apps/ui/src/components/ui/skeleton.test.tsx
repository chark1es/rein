// @vitest-environment jsdom

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { LoadingState, Skeleton, SkeletonFields, SwitchSkeleton } from "./skeleton";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("LoadingState", () => {
  it("keeps its announcement outside the busy area and sets it after the delay", () => {
    vi.useFakeTimers();
    const { container } = render(
      <LoadingState label="Loading issues">
        <Skeleton width={120} height={10} />
      </LoadingState>,
    );
    const status = screen.getByRole("status");
    const busy = container.querySelector('[aria-busy="true"]');
    expect(busy?.classList.contains("q-skel-wait")).toBe(true);
    // The live region is never inside aria-busy content, so nothing defers it.
    expect(status.closest('[aria-busy="true"]')).toBeNull();
    expect(status.className).toContain("sr-only");
    // A live region announces changes: it mounts empty, so a fast load says nothing.
    expect(status.textContent).toBe("");
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(status.textContent).toBe("Loading issues");
    // The placeholder bars stay hidden from assistive tech.
    expect(busy?.querySelector(".q-skel")?.getAttribute("aria-hidden")).toBe("true");
  });

  it("announces nothing when the load ends before the delay", () => {
    vi.useFakeTimers();
    const { unmount } = render(
      <LoadingState label="Loading issues">
        <Skeleton width={120} height={10} />
      </LoadingState>,
    );
    act(() => {
      vi.advanceTimersByTime(100);
    });
    expect(screen.getByRole("status").textContent).toBe("");
    unmount();
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("renders spans when inline, so it can sit inside a paragraph", () => {
    const { container } = render(
      <p>
        <LoadingState inline label="Checking">
          <Skeleton width={80} height={9} />
        </LoadingState>
      </p>,
    );
    expect(container.querySelector("p div")).toBeNull();
    expect(screen.getByRole("status").tagName).toBe("SPAN");
  });
});

describe("skeleton shapes", () => {
  it("draws settings rows with the control the real row has, inside .ctl", () => {
    const { container } = render(<SkeletonFields rows={3} control="switch" />);
    expect(container.querySelectorAll(".q-field")).toHaveLength(3);
    // The phone lone-switch rule matches `.q-field > .ctl > [data-slot=switch-skeleton]`.
    expect(
      container.querySelectorAll('.q-field > .ctl > [data-slot="switch-skeleton"] .q-skel-switch'),
    ).toHaveLength(3);
    const buttons = render(<SkeletonFields rows={2} />).container;
    expect(buttons.querySelectorAll(".q-field > .lab + .ctl > .q-skel")).toHaveLength(2);
  });

  it("gives a reading switch the switch's own footprint and place in the row", () => {
    const { container } = render(<SwitchSkeleton label="Checking" />);
    expect(container.querySelector('[aria-busy="true"] .q-skel-switch')).not.toBeNull();
    // The phone rule that keeps a lone switch on its label's row matches the
    // placeholder too, so the row does not stack and then shift.
    expect(container.firstElementChild?.getAttribute("data-slot")).toBe("switch-skeleton");
    const css = readFileSync("src/styles/quiet.css", "utf8");
    expect(css).toContain(
      '.q-field:has(> .ctl > :is([data-slot="switch"], [data-slot="switch-skeleton"]))',
    );
  });

  it("sizes bars and picks the corner treatment", () => {
    const { container } = render(<Skeleton shape="circle" width={14} height={14} />);
    const bar = container.firstElementChild as HTMLElement;
    expect(bar.className).toContain("q-skel-circle");
    expect(bar.style.width).toBe("14px");
    expect(bar.getAttribute("aria-hidden")).toBe("true");
  });
});

describe("skeleton CSS", () => {
  const css = readFileSync("src/styles/quiet.css", "utf8");

  it("holds the bars back for 180 ms so a fast load never flashes", () => {
    expect(css).toMatch(/\.q-skel-wait \{[^}]*animation: q-skel-reveal 1ms linear 180ms both;/);
  });

  it("stops the pulse under reduced motion", () => {
    expect(css).toMatch(
      /@media \(prefers-reduced-motion: reduce\) \{\s*\.q-skel \{\s*opacity: 0\.7;/,
    );
  });
});

describe("loading regions across the app", () => {
  function sources(dir: string): string[] {
    return readdirSync(dir).flatMap((name) => {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) return sources(path);
      return path.endsWith(".tsx") && !path.includes(".test.") ? [path] : [];
    });
  }

  it("never puts the 180 ms delay on a status element, which would hide its name", () => {
    const offenders = sources("src").filter((path) => {
      const text = readFileSync(path, "utf8");
      // An opening tag that carries both role="status" and q-skel-wait.
      return /<[a-z]+(?=[^>]*role="status")(?=[^>]*q-skel-wait)[^>]*>/s.test(text);
    });
    expect(offenders).toEqual([]);
  });
});
