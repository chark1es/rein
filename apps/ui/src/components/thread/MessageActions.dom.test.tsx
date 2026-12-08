// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { MessageCopyButton, ThreadCite } from "./MessageActions";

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
    store.setState({ ...state, ui: { ...state.ui, composerRestore: null } });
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
    expect(getState().ui.composerRestore).toMatchObject({
      threadId: "th_1",
      prompt: "> cache is cold\n\n",
    });
    expect(window.getSelection()?.isCollapsed ?? true).toBe(true);
    expect(screen.queryByRole("button", { name: "Quote in composer" })).toBeNull();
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
