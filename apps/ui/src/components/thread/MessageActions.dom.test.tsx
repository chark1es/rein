// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";
import { installPopupStubs } from "@/test/popups";
import {
  MessageCopyButton,
  MessageShareButton,
  PRESS_RELEASE_MS,
  ThreadCite,
  TOUCH_SETTLE_MS,
} from "./MessageActions";

await ensureNamespaces(["thread"]);

vi.mock("@/lib/toast", async (actual) => ({
  ...(await actual<typeof import("@/lib/toast")>()),
  pushToast: vi.fn(),
}));

beforeAll(() => installPopupStubs());

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.getSelection()?.removeAllRanges();
});

describe("MessageCopyButton", () => {
  it("copies the message's Markdown source and says Copied", async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    render(<MessageCopyButton text={"**bold** and `code`"} />);
    fireEvent.click(screen.getByRole("button", { name: "Copy message" }));
    expect(writeText).toHaveBeenCalledWith("**bold** and `code`");
    await waitFor(() => expect(screen.getByRole("button", { name: "Copied" })).toBeTruthy());
  });

  it("stays on Copy when the clipboard refuses", async () => {
    const writeText = vi.fn(async () => {
      throw new Error("denied");
    });
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    render(<MessageCopyButton text="x" />);
    fireEvent.click(screen.getByRole("button", { name: "Copy message" }));
    await act(async () => undefined);
    expect(screen.getByRole("button", { name: "Copy message" })).toBeTruthy();
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "error", title: "Couldn’t copy" }),
    );
  });

  describe("on a page without the clipboard API", () => {
    beforeEach(() => vi.mocked(pushToast).mockClear());
    afterEach(() => {
      delete (document as { execCommand?: unknown }).execCommand;
    });

    /** `execCommand`, which copies only with a field selected, as Safari's does. */
    function browserCommand(answer: boolean) {
      const copied = vi.fn();
      Object.defineProperty(document, "execCommand", {
        configurable: true,
        value: () => {
          if (document.activeElement?.tagName !== "TEXTAREA") return false;
          const event = new Event("copy", { bubbles: true, cancelable: true });
          Object.defineProperty(event, "clipboardData", { value: { setData: copied } });
          if (answer) document.dispatchEvent(event);
          return answer;
        },
      });
      return copied;
    }

    it("copies with the browser's own command, and gives the focus back", async () => {
      vi.stubGlobal("navigator", { userAgent: "test", clipboard: undefined });
      const copied = browserCommand(true);
      render(<MessageCopyButton text={"exact\n  text"} />);
      const button = screen.getByRole("button", { name: "Copy message" });
      button.focus();
      fireEvent.click(button);
      expect(copied).toHaveBeenCalledWith("text/plain", "exact\n  text");
      expect(document.activeElement).toBe(button);
      expect(document.querySelector("textarea")).toBeNull();
      await waitFor(() => expect(screen.getByRole("button", { name: "Copied" })).toBeTruthy());
      expect(pushToast).not.toHaveBeenCalled();
    });

    it("says so when that fails too", async () => {
      vi.stubGlobal("navigator", { userAgent: "test", clipboard: undefined });
      browserCommand(false);
      render(<MessageCopyButton text="x" />);
      fireEvent.click(screen.getByRole("button", { name: "Copy message" }));
      await waitFor(() => expect(pushToast).toHaveBeenCalledTimes(1));
      expect(screen.queryByRole("button", { name: "Copied" })).toBeNull();
      expect(document.querySelector("textarea")).toBeNull();
    });
  });
});

describe("MessageShareButton", () => {
  const original = window.matchMedia;
  /** A browser on a touch-first device (no hover), with or without Web Share. */
  function touchBrowser(share?: (data: unknown) => Promise<void>): void {
    window.matchMedia = ((query: string) => ({
      matches: query.includes("hover: none"),
      media: query,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
    })) as unknown as typeof window.matchMedia;
    vi.stubGlobal("navigator", { ...navigator, userAgent: "Mozilla/5.0 (Linux)", share });
  }

  afterEach(() => {
    window.matchMedia = original;
    vi.mocked(pushToast).mockClear();
  });

  it("offers nothing on a computer", () => {
    vi.stubGlobal("navigator", { ...navigator, share: vi.fn() });
    render(<MessageShareButton text="done" title="Fix it" />);
    expect(screen.queryByRole("button", { name: "Share reply" })).toBeNull();
  });

  it("offers nothing where the browser cannot share", () => {
    touchBrowser(undefined);
    render(<MessageShareButton text="done" />);
    expect(screen.queryByRole("button", { name: "Share reply" })).toBeNull();
  });

  it("hands the reply and the thread's title to the share sheet", async () => {
    const share = vi.fn(async () => undefined);
    touchBrowser(share);
    render(<MessageShareButton text={"**Done.** Tests pass."} title="Fix the login test" />);
    fireEvent.click(screen.getByRole("button", { name: "Share reply" }));
    await act(async () => undefined);
    expect(share).toHaveBeenCalledWith({
      title: "Fix the login test",
      text: "**Done.** Tests pass.",
    });
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("stays quiet when the person closes the sheet, and says so when it fails", async () => {
    const share = vi.fn(async () => {
      throw new DOMException("closed", "AbortError");
    });
    touchBrowser(share);
    render(<MessageShareButton text="done" />);
    fireEvent.click(screen.getByRole("button", { name: "Share reply" }));
    await act(async () => undefined);
    expect(pushToast).not.toHaveBeenCalled();
    share.mockImplementationOnce(async () => {
      throw new DOMException("no", "NotAllowedError");
    });
    fireEvent.click(screen.getByRole("button", { name: "Share reply" }));
    await act(async () => undefined);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ variant: "error", title: expect.stringContaining("share sheet") }),
    );
  });
});

describe("ThreadCite", () => {
  let pane: HTMLElement;
  const { getClientRects, getBoundingClientRect } = Range.prototype;

  beforeEach(() => {
    // jsdom lays nothing out: give ranges a box, as a browser would.
    const box = { left: 10, top: 20, right: 90, bottom: 36, width: 80, height: 16 } as DOMRect;
    Range.prototype.getClientRects = () => [box] as unknown as DOMRectList;
    Range.prototype.getBoundingClientRect = () => box;
    pane = document.createElement("div");
    pane.innerHTML = `
      <div data-cite-source><p id="reply">The cache is cold on first start.</p></div>
      <div><p id="mine">my own words</p></div>`;
    document.body.append(pane);
    const state = getState();
    store.setState({ ...state, ui: { ...state.ui, composerRestores: [] } });
  });

  afterEach(() => {
    pane.remove();
    Range.prototype.getClientRects = getClientRects;
    Range.prototype.getBoundingClientRect = getBoundingClientRect;
  });

  function select(id: string, start: number, end: number): void {
    const text = pane.querySelector(`#${id}`)?.firstChild as Text;
    const range = document.createRange();
    range.setStart(text, start);
    range.setEnd(text, end);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    fireEvent.mouseUp(document);
  }

  it("quotes a selection from a reply into the composer", async () => {
    render(<ThreadCite threadId="th_1" container={pane} />);
    select("reply", 4, 18);
    const quote = await screen.findByRole("button", { name: "Quote in composer" });
    fireEvent.click(quote);
    expect(getState().ui.composerRestores[0]).toMatchObject({
      threadId: "th_1",
      prompt: "> cache is cold\n\n",
    });
    expect(window.getSelection()?.isCollapsed ?? true).toBe(true);
    expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
  });

  describe("while something scrolls", () => {
    /** Lets the action's frame run. */
    const frame = () =>
      act(async () => {
        await new Promise((resolve) => requestAnimationFrame(resolve));
      });
    const at = (top: number) => {
      const box = { left: 10, top, right: 90, bottom: top + 16, width: 80, height: 16 } as DOMRect;
      Range.prototype.getClientRects = () => [box] as unknown as DOMRectList;
      Range.prototype.getBoundingClientRect = () => box;
    };
    const quote = () => screen.queryByRole("button", { name: "Quote in composer" });

    beforeEach(() => {
      pane.getBoundingClientRect = () => ({ top: 0, bottom: 400 }) as DOMRect;
    });

    it("stays for a tool's output that scrolls beside the selection", async () => {
      const well = document.createElement("div");
      pane.append(well);
      render(<ThreadCite threadId="th_1" container={pane} />);
      select("reply", 4, 18);
      await screen.findByRole("button", { name: "Quote in composer" });
      const top = quote()?.style.top;
      fireEvent.scroll(well);
      await frame();
      expect(quote()?.style.top).toBe(top);
    });

    it("goes with its words, out of the view and back into it", async () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      select("reply", 4, 18);
      await screen.findByRole("button", { name: "Quote in composer" });
      const top = Number.parseFloat(quote()?.style.top ?? "");
      at(120);
      fireEvent.scroll(pane);
      await frame();
      expect(Number.parseFloat(quote()?.style.top ?? "")).toBe(top + 100);
      at(-60);
      fireEvent.scroll(pane);
      await frame();
      expect(quote()).toBeNull();
      at(20);
      fireEvent.scroll(pane);
      await frame();
      expect(quote()).toBeTruthy();
    });

    it("does not come back after Escape", async () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      select("reply", 4, 18);
      fireEvent.keyDown(await screen.findByRole("button", { name: "Quote in composer" }), {
        key: "Escape",
      });
      fireEvent.scroll(pane);
      await frame();
      expect(quote()).toBeNull();
    });
  });

  /** A finger's long-press selection: no mouseup, only selection changes. */
  function touchSelect(id: string, start: number, end: number): void {
    document.dispatchEvent(
      Object.assign(new Event("pointerdown", { bubbles: true }), { pointerType: "touch" }),
    );
    const text = pane.querySelector(`#${id}`)?.firstChild as Text;
    const range = document.createRange();
    range.setStart(text, start);
    range.setEnd(text, end);
    const selection = window.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    document.dispatchEvent(new Event("selectionchange"));
  }

  describe("on touch", () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it("waits for the handles to stop, then offers a thumb-sized Quote under them", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 9);
      // Still moving: nothing yet.
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS - 50));
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
      // The handle moved on: the wait starts again.
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS - 50));
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
      act(() => vi.advanceTimersByTime(60));
      const quote = screen.getByRole("button", { name: "Quote in composer" });
      expect(quote.hasAttribute("data-touch")).toBe(true);
      // Below the selection's handles, not on the system menu above it.
      expect(Number.parseFloat(quote.style.top)).toBeGreaterThanOrEqual(36 + 30);
    });

    it("keeps the action when the tap on it clears the selection first", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      const quote = screen.getByRole("button", { name: "Quote in composer" });
      fireEvent.pointerDown(quote);
      act(() => {
        window.getSelection()?.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      fireEvent.click(screen.getByRole("button", { name: "Quote in composer" }));
      expect(getState().ui.composerRestores[0]).toMatchObject({
        threadId: "th_1",
        prompt: "> cache is cold\n\n",
      });
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
    });

    it("lets go of a press that ends off the action, so it never quotes a stale selection", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      const quote = screen.getByRole("button", { name: "Quote in composer" });
      // The finger lands on Quote, the tap clears the selection, and the
      // finger slides off and lifts elsewhere: no click follows.
      fireEvent.pointerDown(quote);
      act(() => {
        window.getSelection()?.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      fireEvent.pointerLeave(quote);
      fireEvent.pointerUp(quote);
      act(() => vi.advanceTimersByTime(PRESS_RELEASE_MS));
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
    });

    it("hides after a press that ended without a click once the selection goes", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      const quote = screen.getByRole("button", { name: "Quote in composer" });
      fireEvent.pointerDown(quote);
      fireEvent.lostPointerCapture(quote);
      act(() => vi.advanceTimersByTime(PRESS_RELEASE_MS));
      // The selection is still there, so the action stays for now...
      expect(screen.getByRole("button", { name: "Quote in composer" })).toBeTruthy();
      // ...and goes with it, as it would had it never been pressed.
      act(() => {
        window.getSelection()?.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
    });

    it("still quotes when the click comes just after the finger lifts", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      const quote = screen.getByRole("button", { name: "Quote in composer" });
      fireEvent.pointerDown(quote);
      act(() => {
        window.getSelection()?.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      fireEvent.pointerUp(quote);
      fireEvent.pointerLeave(quote);
      fireEvent.click(screen.getByRole("button", { name: "Quote in composer" }));
      expect(getState().ui.composerRestores[0]).toMatchObject({ prompt: "> cache is cold\n\n" });
    });

    it("comes back under the selection once a scroll settles", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      expect(screen.getByRole("button", { name: "Quote in composer" })).toBeTruthy();
      act(() => {
        pane.dispatchEvent(new Event("scroll"));
      });
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      expect(screen.getByRole("button", { name: "Quote in composer" })).toBeTruthy();
    });

    it("hides when the selection goes away", () => {
      render(<ThreadCite threadId="th_1" container={pane} />);
      touchSelect("reply", 4, 18);
      act(() => vi.advanceTimersByTime(TOUCH_SETTLE_MS));
      act(() => {
        window.getSelection()?.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
    });
  });

  it("offers nothing for the person's own messages", async () => {
    render(<ThreadCite threadId="th_1" container={pane} />);
    select("mine", 0, 6);
    await act(async () => {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
  });
});
