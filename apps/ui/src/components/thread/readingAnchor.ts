/**
 * Keeps the line a reader is at in its place when the text column gets another
 * width (ADR-315). A turn is one row however long it is, so the words above the
 * line wrap anew inside the same row, and no row-based place can hold it.
 *
 * What was last at the top of the view is noted after a scroll. When the width
 * changes, the scroller moves by as much as that moved.
 */

/** How long after a scroll, or a change of what is shown, the place is noted, in ms. */
export const NOTE_AFTER_MS = 150;
/** How long after the last change of width the same place still counts, in ms. */
export const SETTLE_MS = 250;
/** Frames the place is set again in: rows are measured, and new ones mounted, meanwhile. */
const FRAMES = 4;
/** Where the line is looked for, in px below the top: past a gap between blocks. */
const PROBES = [12, 36, 72];

const BLOCK = "p, li, h1, h2, h3, h4, h5, h6, pre, tr, blockquote, .q-bubble, .q-tool, .q-vrow";

/** A place in an element: this share of its height is `below` px under the view's top. */
type Spot = { element: Element; share: number; below: number };

type Place = { block: Spot; row: { key: string; spot: Spot } | null };

function spotIn(element: Element, top: number): Spot {
  const box = element.getBoundingClientRect();
  if (box.top >= top || box.height === 0) return { element, share: 0, below: box.top - top };
  return { element, share: (top - box.top) / box.height, below: 0 };
}

/** How far `spot` is from where it was noted. */
function moved({ share, below }: Spot, element: Element, top: number): number {
  const box = element.getBoundingClientRect();
  return box.top + share * box.height - top - below;
}

export class ReadingAnchor {
  private scroller: HTMLElement | null = null;
  private column: HTMLElement | null = null;
  private place: Place | null = null;
  private width: number | null = null;
  private noting: ReturnType<typeof setTimeout> | null = null;
  private settledAt = 0;
  private frame = 0;

  /** `following`: the end is kept in sight instead, so no line is. */
  constructor(private readonly following: () => boolean) {}

  attach(scroller: HTMLElement, column: HTMLElement): () => void {
    this.scroller = scroller;
    this.column = column;
    const note = () => this.noteSoon();
    const release = () => this.release();
    scroller.addEventListener("scroll", note, { passive: true });
    // The reader moves by themselves: the place they had no longer counts.
    const moves = ["wheel", "touchmove", "pointerdown", "keydown"] as const;
    for (const type of moves) scroller.addEventListener(type, release, { passive: true });
    const observer =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver((entries) => {
            const width = entries.at(-1)?.contentRect.width ?? 0;
            // A hidden pane has none.
            if (width > 0) this.resized(width);
          });
    observer?.observe(column);
    return () => {
      observer?.disconnect();
      scroller.removeEventListener("scroll", note);
      for (const type of moves) scroller.removeEventListener(type, release);
      this.release();
      if (this.noting !== null) clearTimeout(this.noting);
      this.noting = null;
      this.scroller = null;
    };
  }

  /** Forgets the place, because the view goes somewhere else. */
  release(): void {
    cancelAnimationFrame(this.frame);
    this.settledAt = 0;
    this.place = null;
    this.noteSoon();
  }

  private resized(width: number): void {
    const before = this.width;
    this.width = width;
    // Something in the thread got taller or shorter: the note may be off.
    const rewrapped = before !== null && Math.abs(before - width) >= 1;
    if (rewrapped && this.place && !this.following()) {
      this.settledAt = Date.now() + SETTLE_MS;
      cancelAnimationFrame(this.frame);
      this.hold(FRAMES);
    }
    this.noteSoon();
  }

  private hold(frames: number): void {
    if (!this.scroller || !this.place || this.following()) return;
    const by = this.drift(this.place);
    if (Math.abs(by) > 1) this.scroller.scrollTop += by;
    if (frames > 0) this.frame = requestAnimationFrame(() => this.hold(frames - 1));
  }

  private drift({ block, row }: Place): number {
    const top = this.scroller?.getBoundingClientRect().top ?? 0;
    if (block.element.isConnected) return moved(block, block.element, top);
    // The block was drawn anew: its row still says about where it was.
    const element = row
      ? this.column?.querySelector(`[data-row-key="${CSS.escape(row.key)}"]`)
      : null;
    return row && element ? moved(row.spot, element, top) : 0;
  }

  private noteSoon(): void {
    if (!this.scroller) return;
    // At the end there is nothing to hold, and a reply grows many times a second.
    if (this.following()) this.place = null;
    else
      this.noting ??= setTimeout(() => {
        this.noting = null;
        this.note();
      }, NOTE_AFTER_MS);
  }

  private note(): void {
    // While the width changes, the first place counts: noting it again after
    // each step would add up what each one left over.
    if (Date.now() < this.settledAt) this.noteSoon();
    else this.place = this.following() ? null : this.look();
  }

  private look(): Place | null {
    const { scroller, column } = this;
    if (!scroller || !column || typeof document.elementsFromPoint !== "function") return null;
    const view = scroller.getBoundingClientRect();
    for (const down of PROBES) {
      const element = document
        .elementsFromPoint(view.left + view.width / 2, view.top + down)
        .find((each) => each !== column && column.contains(each))
        ?.closest(BLOCK);
      if (!element || !column.contains(element)) continue;
      const row = element.closest<HTMLElement>(".q-vrow");
      // Between two blocks: a little further down there is one.
      if (element === row && down !== PROBES.at(-1)) continue;
      const key = row?.dataset.rowKey;
      return {
        block: spotIn(element, view.top),
        row: row && key !== undefined ? { key, spot: spotIn(row, view.top) } : null,
      };
    }
    return null;
  }
}
