import { screen, waitFor } from "@testing-library/react";
import { expect } from "vitest";

/** Words a loading sentence starts with; none of them may be visible (ADR-072). */
const LOADING_WORDS = /Loading|Reading|Fetching|Detecting|Scanning|Listing|Opening shell/;

/**
 * Checks a load is drawn the ADR-072 way: placeholder bars inside an
 * `aria-busy` region, no visible loading sentence, and the load's name in a
 * visually hidden status that fills in after the shared 180 ms wait.
 */
export async function expectSkeletonLoad(label: string, root: HTMLElement = document.body) {
  expect(root.querySelector('[aria-busy="true"] [data-slot="skeleton"]')).not.toBeNull();
  const visible = root.cloneNode(true) as HTMLElement;
  for (const node of visible.querySelectorAll(".sr-only")) node.remove();
  expect(visible.textContent ?? "").not.toMatch(LOADING_WORDS);
  await waitFor(() =>
    expect(screen.getAllByRole("status").map((node) => node.textContent)).toContain(label),
  );
  const status = screen.getAllByRole("status").find((node) => node.textContent === label);
  expect(status?.className).toContain("sr-only");
  // Beside the busy region, never inside it, so the change is announced.
  expect(status?.closest('[aria-busy="true"]')).toBeNull();
}
