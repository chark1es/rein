import { type RefObject, useLayoutEffect } from "react";
import { rowRevealAsked, rowRevealDone } from "@/lib/rowReveal";
import { getState } from "@/lib/store/appStore";

/**
 * Brings the open thread's row into view when its open asked for it
 * (`askRowReveal`), once the row is there. A row already in view stays put.
 */
export function useRowReveal(root: RefObject<HTMLElement | null>, openId: string | null): void {
  // After every commit: the row can come with a later one (a section that
  // unfolds for it, another computer coming to the front). Nothing asked is
  // one comparison.
  useLayoutEffect(() => {
    if (openId === null || !rowRevealAsked(openId, getState().focus)) return;
    const row = [...(root.current?.querySelectorAll<HTMLElement>("[data-thread-id]") ?? [])].find(
      (element) => element.dataset.threadId === openId,
    );
    if (!row) return;
    rowRevealDone();
    (row.closest(".q-row") ?? row).scrollIntoView({ block: "nearest" });
  });
}
