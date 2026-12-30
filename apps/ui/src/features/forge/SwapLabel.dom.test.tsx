// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ActButton, SwapLabel } from "./SwapLabel";

afterEach(cleanup);

describe("SwapLabel", () => {
  it("lays every word out, and names the button by the one that is on", () => {
    render(
      <button type="button">
        <SwapLabel on={1} labels={["Comment", "Posting…"]} />
      </button>,
    );
    const button = screen.getByRole("button", { name: "Posting…" });
    expect(button.textContent).toContain("Comment");
  });
});

describe("ActButton", () => {
  const draw = (busy: boolean, onClick: () => void) => (
    <ActButton busy={busy} onClick={onClick}>
      Send
    </ActButton>
  );

  it("keeps the focus while it works, and does nothing meanwhile", () => {
    const onClick = vi.fn();
    const view = render(draw(false, onClick));
    const button = screen.getByRole<HTMLButtonElement>("button");
    act(() => button.focus());
    view.rerender(draw(true, onClick));
    // A disabled button is what loses the focus in a browser.
    expect(button.disabled).toBe(false);
    expect(button.getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();
    view.rerender(draw(false, onClick));
    fireEvent.click(button);
    expect(onClick).toHaveBeenCalledOnce();
  });

  it("is an ordinary disabled button when nobody is on it", () => {
    render(draw(true, vi.fn()));
    expect(screen.getByRole<HTMLButtonElement>("button").disabled).toBe(true);
  });
});
