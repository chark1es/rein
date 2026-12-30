// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { reloadPage } from "./staleChunks";
import { holdsTypedWords, watchTypedWords } from "./typedWords";

let stop = () => {};
beforeEach(() => {
  stop = watchTypedWords(window);
});
afterEach(() => {
  stop();
  document.body.innerHTML = "";
});

function field(html: string): HTMLInputElement {
  document.body.insertAdjacentHTML("beforeend", html);
  return document.body.lastElementChild?.querySelector("input, textarea") as HTMLInputElement;
}
function type(into: HTMLInputElement, value: string): void {
  into.value = value;
  into.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("words that are only on the page", () => {
  it("are held from the first key until the field is empty or gone, focused or not", () => {
    const name = field("<form><input /></form>");
    name.value = "as it was saved";
    expect(holdsTypedWords()).toBe(false);
    type(name, "half a na");
    expect(holdsTypedWords()).toBe(true);
    type(name, "");
    expect(holdsTypedWords()).toBe(false);
    type(name, "again");
    name.form?.remove();
    expect(holdsTypedWords()).toBe(false);
  });

  it("are not those of a field that keeps them elsewhere", () => {
    type(field("<div><textarea data-kept-words></textarea></div>"), "a draft");
    type(field('<div class="terminal-surface"><textarea></textarea></div>'), "ls");
    expect(holdsTypedWords()).toBe(false);
  });

  it("have the browser ask before Retry loads the page again", () => {
    const asks = () => {
      const listeners: ((event: Event) => void)[] = [];
      const host = {
        addEventListener: (_type: string, listener: (event: Event) => void) =>
          listeners.push(listener),
        removeEventListener: () => undefined,
        location: { reload: vi.fn() },
      };
      reloadPage(host as unknown as Window);
      expect(host.location.reload).toHaveBeenCalledTimes(1);
      const leave = new Event("beforeunload", { cancelable: true });
      for (const listener of listeners) listener(leave);
      return leave.defaultPrevented;
    };
    expect(asks()).toBe(false);
    type(field("<form><input /></form>"), "a name");
    expect(asks()).toBe(true);
  });
});
