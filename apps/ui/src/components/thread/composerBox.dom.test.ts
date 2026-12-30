// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";

import { isBusy } from "@/lib/platform/otaSafeApply";
import { useComposerBox } from "./useComposerEditor";

// Every box: a thread's and the one of a new thread.
it("holds a reload back while a recalled prompt is only in the box", () => {
  const { result, unmount } = renderHook(() => useComposerBox(""));
  const recalled = { ...result.current.history.current, index: 0 };
  expect(isBusy()).toBe(false);
  act(() => result.current.showRecalled("run the tests", recalled));
  expect(isBusy()).toBe(true);
  // Typed on, it is the draft.
  act(() => result.current.show("run the tests again", true));
  expect(isBusy()).toBe(false);
  act(() => result.current.showRecalled("run the tests", recalled));
  unmount();
  expect(isBusy()).toBe(false);
});
