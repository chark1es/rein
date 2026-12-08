// @vitest-environment jsdom

import { cleanup, render } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { useViewFade, viewKey } from "./use-view-fade";

function View({ view }: { view: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useViewFade(ref, view);
  return (
    <div ref={ref}>
      <main>{view}</main>
    </div>
  );
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("useViewFade", () => {
  it("fades the new view in by opacity only, and not on the first render", () => {
    const animate = vi.fn();
    HTMLElement.prototype.animate = animate as unknown as HTMLElement["animate"];
    const { rerender } = render(<View view="a" />);
    expect(animate).not.toHaveBeenCalled();
    rerender(<View view="b" />);
    expect(animate).toHaveBeenCalledTimes(1);
    expect(animate.mock.calls[0]?.[0]).toEqual([{ opacity: 0 }, { opacity: 1 }]);
    rerender(<View view="b" />);
    expect(animate).toHaveBeenCalledTimes(1);
  });

  it("skips the fade under reduced motion", () => {
    const animate = vi.fn();
    HTMLElement.prototype.animate = animate as unknown as HTMLElement["animate"];
    vi.spyOn(window, "matchMedia").mockImplementation(
      (query: string) => ({ matches: query.includes("reduce") }) as MediaQueryList,
    );
    const { rerender } = render(<View view="a" />);
    rerender(<View view="b" />);
    expect(animate).not.toHaveBeenCalled();
  });
});

function ThreadLike({ view }: { view: string }) {
  const ref = useRef<HTMLDivElement>(null);
  useViewFade(ref, view);
  return (
    <div ref={ref}>
      <main>
        <header data-view-keep="">{view}</header>
        <div data-testid="body">stream</div>
        <div data-testid="dock">composer</div>
      </main>
    </div>
  );
}

describe("useViewFade on a view with a header", () => {
  it("keeps the header visible and fades only the rest", () => {
    const targets: Element[] = [];
    HTMLElement.prototype.animate = function (this: HTMLElement) {
      targets.push(this);
      return { cancel: vi.fn() } as unknown as Animation;
    } as unknown as HTMLElement["animate"];
    const { rerender, getByTestId } = render(<ThreadLike view="a" />);
    rerender(<ThreadLike view="b" />);
    expect(targets).toEqual([getByTestId("body"), getByTestId("dock")]);
    expect(targets.some((target) => target.tagName === "HEADER")).toBe(false);
  });

  it("cancels a fade still running when the view changes again, or goes away", () => {
    const cancels: ReturnType<typeof vi.fn>[] = [];
    HTMLElement.prototype.animate = (() => {
      const cancel = vi.fn();
      cancels.push(cancel);
      return { cancel } as unknown as Animation;
    }) as unknown as HTMLElement["animate"];
    const { rerender, unmount } = render(<ThreadLike view="a" />);
    rerender(<ThreadLike view="b" />);
    expect(cancels).toHaveLength(2);
    // Back (or a second open) mid-transition: the first fade ends at once
    // rather than stacking under the next one.
    rerender(<ThreadLike view="a" />);
    expect(cancels).toHaveLength(4);
    expect(cancels[0]).toHaveBeenCalledTimes(1);
    expect(cancels[1]).toHaveBeenCalledTimes(1);
    expect(cancels[2]).not.toHaveBeenCalled();
    unmount();
    expect(cancels[2]).toHaveBeenCalledTimes(1);
    expect(cancels[3]).toHaveBeenCalledTimes(1);
  });
});

describe("viewKey", () => {
  it("changes with the settings section but not with a selection inside a page", () => {
    const settings = (path: string) =>
      viewKey({ kind: "placeholder", surface: "settings", path }, "main");
    expect(settings("/settings/hosts")).not.toBe(settings("/settings/forges"));
    const pulls = (path: string) =>
      viewKey({ kind: "placeholder", surface: "pulls", path }, "main");
    expect(pulls("/pulls/482")).toBe(pulls("/pulls/479"));
    expect(viewKey({ kind: "thread", threadId: "t1" }, "main")).not.toBe(
      viewKey({ kind: "thread", threadId: "t1" }, "ide"),
    );
  });
});
