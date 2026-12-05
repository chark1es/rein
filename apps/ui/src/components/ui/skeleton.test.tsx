// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { LoadingState, Skeleton, SkeletonFields, SwitchSkeleton } from "./skeleton";

afterEach(cleanup);

describe("LoadingState", () => {
  it("is a busy status region named by a visually hidden label, with the bars hidden", () => {
    render(
      <LoadingState label="Loading issues">
        <Skeleton width={120} height={10} />
      </LoadingState>,
    );
    const region = screen.getByRole("status");
    expect(region.getAttribute("aria-busy")).toBe("true");
    expect(region.textContent).toBe("Loading issues");
    expect(screen.getByText("Loading issues").className).toContain("sr-only");
    const body = region.querySelector(".q-skel-wait");
    expect(body?.getAttribute("aria-hidden")).toBe("true");
    expect(body?.querySelector(".q-skel")).not.toBeNull();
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
  it("draws settings rows with the control the real row has", () => {
    const { container } = render(<SkeletonFields rows={3} control="switch" />);
    expect(container.querySelectorAll(".q-field")).toHaveLength(3);
    expect(container.querySelectorAll(".q-skel-switch")).toHaveLength(3);
  });

  it("gives a reading switch the switch's own footprint", () => {
    render(<SwitchSkeleton label="Checking" />);
    expect(screen.getByRole("status").querySelector(".q-skel-switch")).not.toBeNull();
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
