// @vitest-environment jsdom

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { HeldGroup, LoadingState, Skeleton, SkeletonFields, SwitchSkeleton } from "./skeleton";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("HeldGroup", () => {
  const group = (waiting: boolean) => (
    <HeldGroup waiting={waiting} label="Loading">
      <h2>Sleep</h2>
      <button type="button" role="switch" aria-checked="true" aria-label="Keep awake" />
    </HeldGroup>
  );

  it("draws the same elements while it waits, and none of them can be used or read out", () => {
    vi.useFakeTimers();
    const { container, rerender } = render(group(true));
    const held = container.querySelector(".q-group") as HTMLElement;
    const control = held.querySelector("button");
    expect(held.hasAttribute("inert")).toBe(true);
    expect(held.getAttribute("aria-busy")).toBe("true");
    // The value drawn is a stand-in: nobody is told it is on.
    expect(screen.queryByRole("switch")).toBeNull();
    act(() => vi.advanceTimersByTime(200));
    expect(screen.getByRole("status").textContent).toBe("Loading");
    expect(held.contains(screen.getByRole("status"))).toBe(false);

    rerender(group(false));
    expect(container.querySelector(".q-group")).toBe(held);
    expect(screen.getByRole("switch")).toBe(control);
    expect(held.hasAttribute("inert")).toBe(false);
    expect(held.hasAttribute("data-held")).toBe(false);
  });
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

describe("skeleton contrast", () => {
  const tokens = readFileSync("src/styles/tokens.css", "utf8");
  const css = readFileSync("src/styles/quiet.css", "utf8");

  /** The `--name: oklch(L C H)` values of one theme block. */
  function theme(selector: string): Record<string, [number, number, number]> {
    const start = tokens.indexOf(`${selector} {`);
    const block = tokens.slice(start, tokens.indexOf("\n}", start));
    const values: Record<string, [number, number, number]> = {};
    for (const match of block.matchAll(/--([a-z0-9-]+): oklch\(([\d.]+) ([\d.]+) ([\d.]+)\);/g)) {
      values[match[1] as string] = [Number(match[2]), Number(match[3]), Number(match[4])];
    }
    return values;
  }

  /** OKLCH to gamma-encoded sRGB, the space browsers composite in. */
  function srgb([l, c, h]: [number, number, number]): number[] {
    const a = c * Math.cos((h * Math.PI) / 180);
    const b = c * Math.sin((h * Math.PI) / 180);
    const lp = (l + 0.3963377774 * a + 0.2158037573 * b) ** 3;
    const mp = (l - 0.1055613458 * a - 0.0638541728 * b) ** 3;
    const sp = (l - 0.0894841775 * a - 1.291485548 * b) ** 3;
    const linear = [
      4.0767416621 * lp - 3.3077115913 * mp + 0.2309699292 * sp,
      -1.2684380046 * lp + 2.6097574011 * mp - 0.3413193965 * sp,
      -0.0041960863 * lp - 0.7034186147 * mp + 1.707614701 * sp,
    ];
    return linear.map((x) => {
      const v = Math.min(1, Math.max(0, x));
      return v <= 0.0031308 ? 12.92 * v : 1.055 * v ** (1 / 2.4) - 0.055;
    });
  }

  function luminance(rgb: number[]): number {
    const [r, g, b] = rgb.map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * (r ?? 0) + 0.7152 * (g ?? 0) + 0.0722 * (b ?? 0);
  }

  const mix = Number(
    /\.q-skel \{\s*background: color-mix\(in oklch, var\(--fg\) (\d+)%/.exec(css)?.[1],
  );
  const dimmest = Number(/@keyframes q-pulse \{\s*50% \{\s*opacity: ([\d.]+);/.exec(css)?.[1]);

  it("mixes the bar from the foreground, so it follows the surface under it", () => {
    expect(mix).toBeGreaterThan(0);
    expect(dimmest).toBeGreaterThan(0);
  });

  // The bar at the darkest point of its pulse must still be told apart from
  // the page, the sidebar, a sunk well and a dialog or popover, in both themes.
  for (const [name, selector] of [
    ["light", ":root"],
    ["dark", ".dark"],
  ] as const) {
    it(`stays visible at the pulse's dimmest frame on every ${name} surface`, () => {
      const values = theme(selector);
      const fg = srgb(values.fg ?? theme(":root").fg ?? [0, 0, 0]);
      for (const surface of ["bg", "bg-side", "bg-sunk", "bg-raised"]) {
        const under = srgb(values[surface] as [number, number, number]);
        const alpha = (mix / 100) * dimmest;
        const bar = under.map((value, index) => (fg[index] ?? 0) * alpha + value * (1 - alpha));
        const [hi, lo] = [luminance(bar), luminance(under)].sort((x, y) => y - x);
        const ratio = ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
        expect({ surface, ok: ratio >= 1.09 }).toEqual({ surface, ok: true });
      }
    });
  }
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
