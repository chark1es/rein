// @vitest-environment jsdom

import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useRootFlag } from "./use-root-flag";

function Holder({ active = true }: { active?: boolean }) {
  useRootFlag("pane-modal", active);
  return null;
}

describe("useRootFlag", () => {
  it("marks <html> while any holder is mounted and active", () => {
    const root = document.documentElement;
    const first = render(<Holder />);
    const second = render(<Holder />);
    expect(root.hasAttribute("data-pane-modal")).toBe(true);
    first.unmount();
    expect(root.hasAttribute("data-pane-modal")).toBe(true);
    second.rerender(<Holder active={false} />);
    expect(root.hasAttribute("data-pane-modal")).toBe(false);
    second.unmount();
    expect(root.hasAttribute("data-pane-modal")).toBe(false);
  });
});
