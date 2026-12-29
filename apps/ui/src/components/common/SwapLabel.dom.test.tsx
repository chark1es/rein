// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { SwapLabel } from "./SwapLabel";

afterEach(cleanup);

const button = (on: boolean | number) => (
  <button type="button">
    <SwapLabel labels={["Save", "Saving…", "Saved"]} on={on} />
  </button>
);

describe("SwapLabel", () => {
  it("lays out every label, and names the button by the one shown", () => {
    const { rerender } = render(button(false));
    const save = screen.getByRole("button", { name: "Save" });
    expect(save.textContent).toBe("Save");
    const held = () => [...save.querySelectorAll<HTMLElement>("[data-text]")];
    expect(held().map((node) => node.dataset.text)).toEqual(["Saving…", "Saved"]);
    expect(held().every((node) => node.getAttribute("aria-hidden") === "true")).toBe(true);

    rerender(button(true));
    expect(screen.getByRole("button", { name: "Saving…" })).toBe(save);
    expect(save.textContent).toBe("Saving…");
    expect(held().map((node) => node.dataset.text)).toEqual(["Save", "Saved"]);

    rerender(button(2));
    expect(save.textContent).toBe("Saved");
  });

  it("takes a label once, whichever states share it", () => {
    render(<SwapLabel labels={["Copy", "Copy", "Copied"]} />);
    expect(document.querySelectorAll(".q-swap-i")).toHaveLength(2);
  });
});
