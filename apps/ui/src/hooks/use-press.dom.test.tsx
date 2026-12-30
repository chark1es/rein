// @vitest-environment jsdom

import { act, cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

const pushToast = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", () => ({ pushToast }));

import { ConfirmDialog } from "@/components/common/ConfirmDialog";
import { Menu, MenuContent, MenuItem, MenuTrigger } from "@/components/ui/menu";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";
import { usePress } from "./use-press";

await ensureNamespaces(["common"]);

const send = vi.fn();

function Merge({ commit }: { commit: string }) {
  const press = usePress();
  return (
    <button type="button" {...press.button(commit, { onClick: () => send(commit) })}>
      Merge
    </button>
  );
}

/** A request that comes by itself. */
function Request() {
  const press = usePress({ asks: true });
  return (
    <button type="button" {...press.button("run it", { onClick: () => send("run it") })}>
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

describe("several presses at once", () => {
  /** The click a browser sends for one pointer. */
  const clickOf = (pointerId: number, pointerType = "touch") =>
    fireEvent(
      button(),
      new PointerEvent("click", {
        bubbles: true,
        cancelable: true,
        detail: 1,
        pointerId,
        pointerType,
      }),
    );

  it("never takes the second half of a double click for what took the button's place", () => {
    /** A whole press at a place and a time of its own, down and up on what is there now. */
    const tap = (at: number, clientX = 50) => {
      const where = { pointerId: 9, clientX, clientY: 50, detail: 1 };
      for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
        const event = make(button(), where);
        Object.defineProperty(event, "timeStamp", { value: at });
        fireEvent(button(), event);
      }
    };
    const view = render(<Merge key="a" commit="a" />);
    tap(1_000);
    // The same button pressed twice is the person's own business.
    tap(1_200);
    expect(send.mock.calls).toEqual([["a"], ["a"]]);
    view.rerender(<Merge key="b" commit="b" />);
    tap(1_400);
    // Still pressing: the wait starts again.
    tap(1_900);
    expect(send).toHaveBeenCalledTimes(2);
    expect(pushToast).toHaveBeenCalledTimes(2);
    tap(2_600);
    expect(send).toHaveBeenLastCalledWith("b");
    // Somewhere else is no double click.
    view.rerender(<Merge key="c" commit="c" />);
    tap(2_700, 200);
    expect(send).toHaveBeenLastCalledWith("c");
  });

  it("does not answer a request that came up in the moment of the press", () => {
    render(<Request />);
    const shown = performance.now();
    const tap = (at: number) => {
      const where = { pointerId: 11, clientX: 610, clientY: 610, detail: 1 };
      for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
        const event = make(button(), where);
        Object.defineProperty(event, "timeStamp", { value: at });
        fireEvent(button(), event);
      }
    };
    tap(shown + 50);
    expect(send).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledTimes(1);
    tap(shown + 5_000);
    expect(send).toHaveBeenCalledExactlyOnceWith("run it");
  });

  it("does not let a key answer for the mouse", () => {
    const view = render(<Merge commit="a" />);
    fireEvent.pointerDown(button(), { pointerId: 1 });
    fireEvent.keyDown(button(), { key: " " });
    view.rerender(<Merge commit="b" />);
    clickOf(1, "mouse");
    expect(send).not.toHaveBeenCalled();
    // The key was put down before the change, too.
    fireEvent.click(button(), { detail: 0 });
    expect(send).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledTimes(2);
  });

  it("judges each finger by its own beginning", () => {
    const view = render(<Merge commit="a" />);
    fireEvent.pointerDown(button(), { pointerId: 1 });
    view.rerender(<Merge commit="b" />);
    fireEvent.pointerDown(button(), { pointerId: 2 });
    clickOf(1);
    expect(send).not.toHaveBeenCalled();
    clickOf(2);
    expect(send.mock.calls).toEqual([["b"]]);
  });

  it("lets a click nothing began through only while nothing is down there", () => {
    render(<Merge commit="a" />);
    fireEvent.pointerDown(button(), { pointerId: 1 });
    fireEvent.click(button(), { detail: 0 });
    expect(send).not.toHaveBeenCalled();
    // Let go of somewhere else: no click follows, and nothing is left of it.
    fireEvent.pointerUp(document.body, { pointerId: 1 });
    fireEvent.click(button(), { detail: 0 });
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("answers no card that took another's place under a finger", () => {
    const view = render(<Merge key="a" commit="a" />);
    fireEvent.pointerDown(button(), { pointerId: 7 });
    view.rerender(<Merge key="b" commit="b" />);
    fireEvent.pointerUp(button(), { pointerId: 7 });
    clickOf(7);
    expect(send).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledTimes(1);
    // A screen reader's click there has no pointer that went down.
    fireEvent.click(button(), { detail: 0 });
    expect(send.mock.calls).toEqual([["b"]]);
  });

  it("does not take one finger's release for another finger's click", () => {
    const cards = (first: boolean) => (
      <>
        {first && <button type="button">Old</button>}
        <Merge commit="b" />
      </>
    );
    const view = render(cards(true));
    fireEvent.pointerDown(screen.getByRole("button", { name: "Old" }), { pointerId: 21 });
    // Let go of without a click, as a long press can be.
    fireEvent.pointerDown(button(), { pointerId: 22 });
    fireEvent.pointerUp(button(), { pointerId: 22 });
    view.rerender(cards(false));
    fireEvent.pointerUp(button(), { pointerId: 21 });
    clickOf(21);
    expect(send).not.toHaveBeenCalled();
    clickOf(22);
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("takes a click like a pointer's when no pointer went down anywhere", async () => {
    // What the tests before this one put down is over (`test/setup.ts`).
    render(<Merge commit="a" />);
    clickOf(9);
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("forgets a touch that became a scroll, so a screen reader can answer the next question", async () => {
    const onConfirm = vi.fn();
    const dialog = (open: boolean, title: string) => (
      <ConfirmDialog
        open={open}
        title={title}
        description="It goes into main."
        confirmLabel="Merge"
        onOpenChange={() => undefined}
        onConfirm={onConfirm}
      />
    );
    const view = render(dialog(true, "Merge #7?"));
    await screen.findByRole("alertdialog");
    fireEvent.pointerDown(button(), { pointerId: 4 });
    fireEvent.pointerCancel(button(), { pointerId: 4 });
    view.rerender(dialog(true, "Merge #8?"));
    fireEvent.click(button(), { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it("forgets what was still down on a dialog that closed", async () => {
    const onConfirm = vi.fn();
    const dialog = (open: boolean, title: string) => (
      <ConfirmDialog
        open={open}
        title={title}
        description="It goes into main."
        confirmLabel="Merge"
        onOpenChange={() => undefined}
        onConfirm={onConfirm}
      />
    );
    const view = render(dialog(true, "Merge #7?"));
    await screen.findByRole("alertdialog");
    fireEvent.pointerDown(button(), { pointerId: 4 });
    view.rerender(dialog(false, "Merge #7?"));
    view.rerender(dialog(true, "Merge #8?"));
    await screen.findByText("Merge #8?");
    fireEvent.click(button(), { detail: 0 });
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });
});

let move: (to: string) => void = () => undefined;
function Rows() {
  const press = usePress();
  const [to, setTo] = useState("private");
  move = setTo;
  return (
    <Menu>
      <MenuTrigger>More</MenuTrigger>
      <MenuContent>
        <MenuItem {...press.item(to, () => send(to))}>Push</MenuItem>
      </MenuContent>
    </Menu>
  );
}
describe("a menu's row that a press is dragged onto", () => {
  beforeAll(installPopupStubs);

  const mouse = { pointerId: 1, pointerType: "mouse", button: 0 };
  /** Presses More, holds it, and moves onto the row. */
  async function drag() {
    render(<Rows />);
    fireEvent.pointerDown(screen.getByRole("button", { name: "More" }), mouse);
    const row = await screen.findByRole("menuitem", { name: "Push" });
    // The menu takes a release for a choice only after a while.
    await act(async () => new Promise((resolve) => setTimeout(resolve, 220)));
    fireEvent.pointerEnter(row, { ...mouse, buttons: 1 });
    return () => fireEvent.pointerUp(row, { ...mouse, clientX: 40, clientY: 40 });
  }

  it("does what the row said when the pointer came onto it", async () => {
    const release = await drag();
    release();
    expect(send.mock.calls).toEqual([["private"]]);
  });

  it("does nothing when the row says something else by the release", async () => {
    const release = await drag();
    act(() => move("public"));
    release();
    expect(send).not.toHaveBeenCalled();
    expect(pushToast).toHaveBeenCalledTimes(1);
  });
});
