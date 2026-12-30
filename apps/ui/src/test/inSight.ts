/**
 * jsdom has no layout, so no approval's card can be read there and the chords
 * answer nothing (`hooks/approvalShortcut.ts`). This lays what a card asks out in
 * the window, with nothing over it unless a test says so.
 */
let over: Element | null = null;

const BOX = { x: 20, y: 20, left: 20, top: 20, right: 420, bottom: 80, width: 400, height: 60 };

export function installApprovalInSight(): void {
  over = null;
  const measure = Element.prototype.getBoundingClientRect;
  Element.prototype.getBoundingClientRect = function (this: Element) {
    return this.matches("[data-approval-asks]")
      ? ({ ...BOX, toJSON: () => BOX } as DOMRect)
      : measure.call(this);
  };
  document.elementFromPoint = () =>
    over ?? document.querySelector("[data-approval-answerable] [data-approval-asks]");
}

/** Something lies over the card's text; null takes it away. */
export function coverApproval(cover: Element | null): void {
  over = cover;
}

/**
 * Makes the card's text `height` pixels long in its box of 60, at its top; scrolls
 * it with what is returned.
 */
export function makeApprovalLong(height: number): (to: number) => void {
  const asks = document.querySelector<HTMLElement>("[data-approval-asks]");
  // i18n-ignore-next-line: a test failure, not copy
  if (!asks) throw new Error("no approval on the page");
  Object.defineProperty(asks, "scrollHeight", { configurable: true, value: height });
  return (to) => {
    asks.scrollTop = to;
    asks.dispatchEvent(new Event("scroll"));
  };
}
