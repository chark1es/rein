// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { Sheet, SheetContent, SheetTitle } from "@/components/ui/sheet";
import { useOpenAfterMount } from "./use-open-after-mount";

type Seen = { open?: boolean; defaultOpen?: boolean; hasChange: boolean };

function Probe(props: {
  open?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean, details: string) => void;
  seen: Seen[];
  expose?: (change: ((open: boolean, details: string) => void) | undefined) => void;
}) {
  const { seen, expose, ...rest } = props;
  const passed = useOpenAfterMount(rest);
  seen.push({
    ...(passed.open === undefined ? {} : { open: passed.open }),
    ...(passed.defaultOpen === undefined ? {} : { defaultOpen: passed.defaultOpen }),
    hasChange: passed.onOpenChange !== undefined,
  });
  expose?.(passed.onOpenChange);
  return null;
}

afterEach(() => {
  cleanup();
});

describe("useOpenAfterMount", () => {
  it("renders a popup that starts open closed first, then open before paint", () => {
    const seen: Seen[] = [];
    render(<Probe open seen={seen} />);
    expect(seen.map((entry) => entry.open)).toEqual([false, true]);
  });

  it("turns defaultOpen into an open the popup did not start with", () => {
    const seen: Seen[] = [];
    render(<Probe defaultOpen seen={seen} />);
    expect(seen.map((entry) => entry.open)).toEqual([false, true]);
    expect(seen.every((entry) => entry.defaultOpen === undefined)).toBe(true);
  });

  it("closes an uncontrolled popup and still reports the change", () => {
    const seen: Seen[] = [];
    const onOpenChange = vi.fn();
    let change: ((open: boolean, details: string) => void) | undefined;
    render(
      <Probe
        defaultOpen
        onOpenChange={onOpenChange}
        seen={seen}
        expose={(next) => {
          change = next;
        }}
      />,
    );
    act(() => change?.(false, "escape"));
    expect(seen.at(-1)?.open).toBe(false);
    expect(onOpenChange).toHaveBeenCalledWith(false, "escape");
  });

  it("leaves a controlled popup to its owner after the first open", () => {
    const seen: Seen[] = [];
    const { rerender } = render(<Probe open seen={seen} />);
    rerender(<Probe open={false} seen={seen} />);
    expect(seen.at(-1)?.open).toBe(false);
  });

  it("passes the props of a popup that starts closed through unchanged", () => {
    const seen: Seen[] = [];
    const onOpenChange = vi.fn();
    const { rerender } = render(<Probe seen={seen} />);
    rerender(<Probe open={false} onOpenChange={onOpenChange} seen={seen} />);
    rerender(<Probe open onOpenChange={onOpenChange} seen={seen} />);
    expect(seen).toEqual([
      { hasChange: false },
      { open: false, hasChange: true },
      { open: true, hasChange: true },
    ]);
  });
});

describe("Sheet", () => {
  it("still shows a sheet that mounts open", () => {
    render(
      <Sheet defaultOpen>
        <SheetContent>
          <SheetTitle>Run a command</SheetTitle>
        </SheetContent>
      </Sheet>,
    );
    expect(screen.getByRole("dialog", { name: "Run a command" })).toBeTruthy();
  });
});
