// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { SwapLabel, SwapText } from "./SwapLabel";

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

describe("SwapText", () => {
  it("says one of the texts and keeps the others' room, wrapping", () => {
    const texts = ["A long hint about what it does.", "Sign in first."];
    const { container, rerender } = render(<SwapText texts={texts} on={0} />);
    expect(container.textContent).toBe(texts[0]);
    expect(container.querySelector(".q-swap-lines")).not.toBeNull();
    rerender(<SwapText texts={texts} on={1} />);
    expect(container.textContent).toBe("Sign in first.");
    expect(container.querySelector<HTMLElement>("[data-text]")?.dataset.text).toBe(texts[0]);
  });

  it("says nothing before it is known which is true, and keeps the room of each", () => {
    const texts = ["Tools are on.", "No tools are offered to these sessions."];
    const { container } = render(<SwapText texts={texts} on={null} />);
    expect(container.textContent).toBe("");
    const room = [...container.querySelectorAll<HTMLElement>("[data-text]")];
    expect(room.map((node) => node.dataset.text)).toEqual(texts);
  });
});
