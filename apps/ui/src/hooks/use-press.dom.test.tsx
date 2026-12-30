// @vitest-environment jsdom

import { cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const pushToast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", () => ({ pushToast }));

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { usePress } from "./use-press";

const send = vi.fn();

function Merge({ commit }: { commit: string }) {
  const press = usePress();
  return (
    <button type="button" {...press.button(commit, { onClick: () => send(commit) })}>
      Merge
    </button>
  );
}

const button = () => screen.getByRole("button", { name: "Merge" });
const click = () => fireEvent.click(button(), { detail: 1 });

afterEach(() => {
  cleanup();
  send.mockReset();
  pushToast.mockReset();
});

describe("a press is decided when it begins", () => {
  it.each([
    ["the pointer", () => fireEvent.pointerDown(button()), click],
    [
      "Space",
      () => fireEvent.keyDown(button(), { key: " " }),
      () => fireEvent.click(button(), { detail: 0 }),
    ],
  ])("does nothing when what it was about changed while %s was down", (_what, down, up) => {
    const view = render(<Merge commit="a" />);
    down();
    view.rerender(<Merge commit="b" />);
    up();
    expect(send).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: expect.stringContaining("nothing was done") }),
    );
    // The next one is about what is there now.
    down();
    up();
    expect(send.mock.calls).toEqual([["b"]]);
  });

  it("goes through when nothing changed, and without a press before it", () => {
    render(<Merge commit="a" />);
    fireEvent.pointerDown(button());
    click();
    // A screen reader's click has neither pointer nor key.
    fireEvent.click(button());
    expect(send).toHaveBeenCalledTimes(2);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("takes a held Enter for one press, wherever it was put down", () => {
    render(<Merge commit="a" />);
    const press = (key: string, repeat: boolean) => {
      const event = createEvent.keyDown(button(), { key, repeat });
      fireEvent(button(), event);
      return event.defaultPrevented;
    };
    expect(press("Enter", false)).toBe(false);
    expect(press("Enter", true)).toBe(true);
    // Put down on something else, it presses nothing here at all.
    fireEvent.blur(button());
    expect(press(" ", true)).toBe(true);
    expect(press(" ", false)).toBe(false);
    expect(press(" ", true)).toBe(false);
  });

  it("answers no other question of a dialog than the one it began on", async () => {
    const onConfirm = vi.fn();
    const dialog = (commit: string) => (
      <ConfirmDialog
        open
        title="Merge #7?"
        description="It goes into main."
        confirmLabel="Merge"
        about={commit}
        onOpenChange={() => undefined}
        onConfirm={onConfirm}
      />
    );
    const view = render(dialog("a"));
    await screen.findByRole("alertdialog");
    fireEvent.pointerDown(button());
    view.rerender(dialog("b"));
    click();
    expect(onConfirm).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledTimes(1);
  });
});
