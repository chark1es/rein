// @vitest-environment jsdom

import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SECOND_PRESS_MS, TwoStepNote, useTwoStep } from "./twoStep";

const send = vi.fn();

function Merge({ head = "a" }: { head?: string }) {
  const step = useTwoStep<"merge">(head);
  return (
    <div>
      <button type="button" {...step.button("merge", send)}>
        {step.armed ? "Confirm merge" : "Merge"}
      </button>
      {step.armed ? (
        <button type="button" {...step.cancel}>
          Cancel
        </button>
      ) : null}
      <TwoStepNote id={step.noteId("merge")}>
        {step.armed ? "It goes into main." : null}
      </TwoStepNote>
    </div>
  );
}

const button = () => screen.getByRole("button", { name: /merge/i });
const armed = () => screen.queryByRole("button", { name: "Confirm merge" }) !== null;
const wait = (ms: number) => act(async () => vi.advanceTimersByTime(ms));

/** What a browser does with a key on a button: Enter clicks, unless the keydown was refused. */
function enter(repeat = false): void {
  const down = createEvent.keyDown(button(), { key: "Enter", repeat });
  fireEvent(button(), down);
  if (!down.defaultPrevented) fireEvent.click(button(), { detail: 0 });
}

beforeEach(() => {
  vi.useFakeTimers();
  render(<Merge />);
});
afterEach(() => {
  cleanup();
  send.mockReset();
  vi.useRealTimers();
});

describe("a button that asks for a second press", () => {
  it("sends on the second press after a pause, once", async () => {
    fireEvent.click(button(), { detail: 1 });
    expect(armed()).toBe(true);
    await wait(SECOND_PRESS_MS);
    fireEvent.click(button(), { detail: 1 });
    expect(send).toHaveBeenCalledOnce();
    expect(armed()).toBe(false);
  });

  it.each([
    ["a double click", 2],
    // iOS sends both taps with a count of one, a keyboard both presses with none.
    ["a double tap", 1],
    ["two quick presses of a key", 0],
  ])("takes %s for one press", async (_what, detail) => {
    fireEvent.click(button(), { detail: detail === 0 ? 0 : 1 });
    await wait(200);
    fireEvent.click(button(), { detail });
    expect(send).not.toHaveBeenCalled();
    expect(armed()).toBe(true);
  });

  it("takes no press for an answer that began before it asked, however late it ends", async () => {
    // Two fingers go down together; the first one's click asks.
    fireEvent.pointerDown(button(), { pointerId: 1 });
    fireEvent.pointerDown(button(), { pointerId: 2 });
    fireEvent.click(button(), { detail: 1 });
    expect(armed()).toBe(true);
    await wait(SECOND_PRESS_MS * 2);
    fireEvent.click(button(), { detail: 1 });
    expect(send).not.toHaveBeenCalled();
    expect(armed()).toBe(true);
    // One that begins now is an answer.
    await wait(SECOND_PRESS_MS);
    fireEvent.pointerDown(button(), { pointerId: 1 });
    fireEvent.click(button(), { detail: 1 });
    expect(send).toHaveBeenCalledOnce();
  });

  it("is not worn down by quick presses: each one starts the pause again", async () => {
    for (let press = 0; press < 10; press += 1) {
      fireEvent.click(button(), { detail: 0 });
      await wait(SECOND_PRESS_MS - 100);
    }
    expect(send).not.toHaveBeenCalled();
    await wait(SECOND_PRESS_MS);
    fireEvent.click(button(), { detail: 0 });
    expect(send).toHaveBeenCalledOnce();
  });

  it("takes a held key for one press, however long it is held", async () => {
    enter();
    expect(armed()).toBe(true);
    for (let repeat = 0; repeat < 100; repeat += 1) {
      await wait(50);
      enter(true);
    }
    // Released and pressed again, it is the second press.
    await wait(SECOND_PRESS_MS);
    enter();
    expect(send).toHaveBeenCalledOnce();
  });

  it("is not asked by a key that was already held when the focus arrived", () => {
    enter(true);
    expect(armed()).toBe(false);
  });

  it("forgets the first press when what it was about changes", async () => {
    cleanup();
    const view = render(<Merge head="a" />);
    fireEvent.click(button());
    await wait(SECOND_PRESS_MS);
    view.rerender(<Merge head="b" />);
    expect(armed()).toBe(false);
    fireEvent.click(button());
    expect(send).not.toHaveBeenCalled();
  });

  it("announces what it does in a line that was there before, and names it on the button", () => {
    const line = screen.getByRole("status");
    expect(line.textContent).toBe("");
    expect(button().getAttribute("aria-describedby")).toBeNull();
    fireEvent.click(button());
    expect(screen.getByRole("status")).toBe(line);
    expect(line.textContent).toBe("It goes into main.");
    expect(button().getAttribute("aria-describedby")).toBe(line.id);
  });

  it.each(["Cancel", "Escape"])(
    "gives the focus back to the button when %s takes Cancel away",
    (how) => {
      cleanup();
      render(<Merge head="a" />);
      fireEvent.click(button());
      const cancel = screen.getByRole("button", { name: "Cancel" });
      cancel.focus();
      if (how === "Cancel") fireEvent.click(cancel);
      else fireEvent.keyDown(cancel, { key: "Escape" });
      expect(armed()).toBe(false);
      expect(document.activeElement).toBe(button());
    },
  );

  it("puts the focus beside the button, not on it, when what it is about changes", () => {
    cleanup();
    const view = render(<Merge head="a" />);
    fireEvent.click(button());
    screen.getByRole("button", { name: "Cancel" }).focus();
    view.rerender(<Merge head="b" />);
    expect(armed()).toBe(false);
    expect(document.activeElement).not.toBe(button());
    expect(document.activeElement?.contains(button())).toBe(true);
  });
});
