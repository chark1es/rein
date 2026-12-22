import { act, fireEvent, type RenderResult, render } from "@testing-library/react";
import type { ReactElement } from "react";

/**
 * Settings folds every computer but the one in front under All computers;
 * opens the folded ones, as a person would before using them.
 */
export function openComputers(): void {
  for (const button of document.querySelectorAll('.q-scope-section-h > [aria-expanded="false"]'))
    act(() => {
      fireEvent.click(button);
    });
}

export function renderOpen(ui: ReactElement): RenderResult {
  const result = render(ui);
  openComputers();
  return result;
}
