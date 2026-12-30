import { afterEach } from "vitest";
import { installPopupStubs } from "@/test/popups";

if (typeof window !== "undefined") {
  installPopupStubs();
  // A test can put a pointer down and end without letting go of it. No browser
  // does, and `usePress` remembers each one for the whole window: the next test's
  // click would count as begun somewhere else.
  const { PointerEvent } = window;
  const down = new Set<number>();
  window.addEventListener("pointerdown", (event) => void down.add(event.pointerId), true);
  afterEach(() => {
    for (const pointerId of down) {
      window.dispatchEvent(new PointerEvent("pointercancel", { pointerId }));
    }
    down.clear();
  });
}
