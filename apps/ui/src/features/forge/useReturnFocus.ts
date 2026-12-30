import { useLayoutEffect, useRef } from "react";

/**
 * Gives the focus back to the button that opened an editor once the editor
 * closes with the focus in it. Put the ref on that button.
 */
export function useReturnFocus<T extends HTMLElement = HTMLButtonElement>(open: boolean) {
  const opener = useRef<T>(null);
  const was = useRef(open);
  useLayoutEffect(() => {
    const lost = document.activeElement === null || document.activeElement === document.body;
    if (was.current && !open && lost) opener.current?.focus({ preventScroll: true });
    was.current = open;
  }, [open]);
  return opener;
}
