// @vitest-environment jsdom

import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { HarnessModel } from "@/gen";

const toasts = vi.hoisted(() => vi.fn());
vi.mock("@/lib/store/appStore", () => ({ pushToast: toasts }));

import type { NewThreadTarget } from "@/lib/store/appStore";
import { acceptedPromptLink, handToDraft, resetPromptLinksForTests } from "./offers";
import type { PromptLink } from "./promptLink";
import {
  type DraftForLink,
  MODEL_WAIT_MS,
  useAcceptedPromptLink,
  withLinkPrompt,
} from "./useAcceptedPromptLink";

const target: NewThreadTarget = { host: "h", workspace: "/code/api" };

const link = (over: Partial<PromptLink> = {}): PromptLink => ({
  prompt: "Fix it",
  repo: null,
  harness: null,
  model: null,
  cleaned: false,
  ...over,
});

const model = (id: string) => ({ id }) as HarnessModel;

function draft(over: Partial<DraftForLink> = {}): DraftForLink {
  return {
    target,
    ready: true,
    text: "",
    setText: vi.fn(),
    harness: "claude_code",
    harnesses: ["claude_code", "codex"],
    harnessesKnown: true,
    harnessReady: true,
    setHarness: vi.fn(),
    models: [],
    modelsKnown: false,
    pickedModel: null,
    setModel: vi.fn(),
    ...over,
  };
}

afterEach(() => {
  vi.useRealTimers();
  cleanup();
  resetPromptLinksForTests();
  toasts.mockClear();
});

describe("filling a draft from an accepted prompt link", () => {
  it("adds the prompt once, below the draft's own text", () => {
    const view = draft({ text: "Mine\n" });
    handToDraft({ target, link: link() });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    rerender();
    expect(view.setText).toHaveBeenCalledTimes(1);
    expect(view.setText).toHaveBeenCalledWith("Mine\n\nFix it");
    expect(acceptedPromptLink()).toBeNull();
    expect(withLinkPrompt("  ", "Fix it")).toBe("Fix it");
  });

  it("waits for its own draft", () => {
    const other = draft({ target: { host: "h", chat: true } });
    const early = draft({ ready: false });
    handToDraft({ target, link: link() });
    renderHook(() => useAcceptedPromptLink(other));
    renderHook(() => useAcceptedPromptLink(early));
    expect(other.setText).not.toHaveBeenCalled();
    expect(early.setText).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).not.toBeNull();
  });

  it("sets the harness, then a model that harness lists", () => {
    let view = draft();
    handToDraft({ target, link: link({ harness: "codex", model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    expect(view.setHarness).toHaveBeenCalledWith("codex");
    const setText = view.setText;
    view = draft({ harness: "codex", setText });
    rerender();
    expect(view.setModel).not.toHaveBeenCalled();
    view = draft({ harness: "codex", setText, models: [model("gpt-x")], modelsKnown: true });
    rerender();
    expect(view.setModel).toHaveBeenCalledWith("gpt-x");
    expect(setText).toHaveBeenCalledTimes(1);
    expect(acceptedPromptLink()).toBeNull();
  });

  it("keeps the draft's model and says so when the link's is not offered", async () => {
    const view = draft({ models: [model("other")], modelsKnown: true });
    handToDraft({ target, link: link({ harness: "claude_code", model: "made-up" }) });
    renderHook(() => useAcceptedPromptLink(view));
    expect(view.setModel).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
    await vi.waitFor(() => expect(toasts).toHaveBeenCalledTimes(1));
  });

  it("waits past an incomplete list for the model, and says nothing meanwhile", () => {
    const setText = vi.fn();
    let view = draft({ setText, models: [model("old")] });
    handToDraft({ target, link: link({ model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    expect(acceptedPromptLink()).not.toBeNull();
    expect(toasts).not.toHaveBeenCalled();
    view = draft({ setText, models: [model("old"), model("gpt-x")], modelsKnown: true });
    rerender();
    expect(view.setModel).toHaveBeenCalledWith("gpt-x");
    expect(setText).toHaveBeenCalledTimes(1);
  });

  it("stops waiting for a list that never comes; the prompt stays", async () => {
    vi.useFakeTimers();
    const view = draft();
    handToDraft({ target, link: link({ model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    act(() => vi.advanceTimersByTime(MODEL_WAIT_MS - 1));
    // Drawing again does not start the wait over.
    rerender();
    expect(acceptedPromptLink()).not.toBeNull();
    act(() => vi.advanceTimersByTime(1));
    expect(acceptedPromptLink()).toBeNull();
    expect(view.setText).toHaveBeenCalledWith("Fix it");
    expect(view.setModel).not.toHaveBeenCalled();
    vi.useRealTimers();
    await vi.waitFor(() => expect(toasts).toHaveBeenCalledTimes(1));
  });

  it("keeps the draft's model when the list arrives after an unmounted wait expires", async () => {
    vi.useFakeTimers();
    const view = draft();
    handToDraft({ target, link: link({ model: "late" }) });
    renderHook(() => useAcceptedPromptLink(view)).unmount();
    vi.advanceTimersByTime(MODEL_WAIT_MS + 1);
    const next = draft({ setText: view.setText, models: [model("late")], modelsKnown: true });
    renderHook(() => useAcceptedPromptLink(next));
    expect(next.setModel).not.toHaveBeenCalled();
    expect(view.setText).toHaveBeenCalledTimes(1);
    expect(acceptedPromptLink()).toBeNull();
    vi.useRealTimers();
    await vi.waitFor(() => expect(toasts).toHaveBeenCalledTimes(1));
  });

  it("changes harness even when the open draft already had a model picked", () => {
    let view = draft({ pickedModel: "old" });
    handToDraft({ target, link: link({ harness: "codex", model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    expect(view.setHarness).toHaveBeenCalledWith("codex");
    view = draft({ harness: "codex", models: [model("gpt-x")] });
    rerender();
    expect(view.setModel).toHaveBeenCalledWith("gpt-x");
    expect(acceptedPromptLink()).toBeNull();
  });

  it("applies a model-only link over a pick that predates the link", () => {
    const view = draft({ pickedModel: "old", models: [model("old"), model("new")] });
    handToDraft({ target, link: link({ model: "new" }) });
    renderHook(() => useAcceptedPromptLink(view));
    expect(view.setModel).toHaveBeenCalledWith("new");
    expect(acceptedPromptLink()).toBeNull();
  });

  it("preserves a change to an existing pick while detection is pending", () => {
    let view = draft({ pickedModel: "old", harnessesKnown: false });
    handToDraft({ target, link: link({ model: "new" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    expect(acceptedPromptLink()).not.toBeNull();
    view = draft({ pickedModel: "mine", models: [model("mine"), model("new")] });
    rerender();
    expect(view.setModel).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
  });

  it("gives way to a model the person picks while the list is read", () => {
    const setText = vi.fn();
    let view = draft({ setText });
    handToDraft({ target, link: link({ model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    view = draft({ setText, models: [model("mine"), model("gpt-x")], pickedModel: "mine" });
    rerender();
    expect(view.setModel).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
    expect(toasts).not.toHaveBeenCalled();
  });

  it("adds the prompt once when the draft is drawn anew during the wait", () => {
    const view = draft();
    handToDraft({ target, link: link({ model: "gpt-x" }) });
    renderHook(() => useAcceptedPromptLink(view)).unmount();
    renderHook(() => useAcceptedPromptLink(view));
    expect(view.setText).toHaveBeenCalledTimes(1);
  });

  it.each(["claude_code", null] as const)(
    "leaves a new harness alone when the draft started on the right one (%s)",
    (harness) => {
      let view = draft();
      handToDraft({ target, link: link({ harness, model: "shared" }) });
      const { rerender } = renderHook(() => useAcceptedPromptLink(view));
      expect(acceptedPromptLink()).not.toBeNull();
      view = draft({ harness: "codex", models: [model("shared")], modelsKnown: true });
      rerender();
      expect(view.setHarness).not.toHaveBeenCalled();
      expect(view.setModel).not.toHaveBeenCalled();
      expect(acceptedPromptLink()).toBeNull();
      expect(toasts).not.toHaveBeenCalled();
    },
  );

  it("waits for the automatic choice before looking up a model-only link", () => {
    let view = draft({ harnessesKnown: false, harnessReady: false, modelsKnown: true });
    handToDraft({ target, link: link({ model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    view = draft({ harnesses: ["codex"], harnessReady: false, modelsKnown: true });
    rerender();
    expect(acceptedPromptLink()).not.toBeNull();
    view = draft({ harness: "codex", harnesses: ["codex"], models: [model("gpt-x")] });
    rerender();
    expect(view.setModel).toHaveBeenCalledWith("gpt-x");
    expect(acceptedPromptLink()).toBeNull();
  });

  it("restores the linked harness after the draft resets to its first choice", () => {
    let view = draft();
    const setText = view.setText;
    handToDraft({ target, link: link({ harness: "codex", model: "gpt-x" }) });
    const first = renderHook(() => useAcceptedPromptLink(view));
    view = draft({ harness: "codex", setText });
    first.rerender();
    first.unmount();
    view = draft({ setText });
    const next = renderHook(() => useAcceptedPromptLink(view));
    expect(view.setHarness).toHaveBeenCalledWith("codex");
    view = draft({ harness: "codex", setText, models: [model("gpt-x")] });
    next.rerender();
    expect(view.setModel).toHaveBeenCalledWith("gpt-x");
    expect(setText).toHaveBeenCalledTimes(1);
    expect(acceptedPromptLink()).toBeNull();
  });

  it("keeps the original deadline across a remount", async () => {
    vi.useFakeTimers();
    const view = draft();
    handToDraft({ target, link: link({ model: "late" }) });
    const first = renderHook(() => useAcceptedPromptLink(view));
    vi.advanceTimersByTime(MODEL_WAIT_MS - 100);
    first.unmount();
    renderHook(() => useAcceptedPromptLink(view));
    expect(acceptedPromptLink()).not.toBeNull();
    act(() => vi.advanceTimersByTime(100));
    expect(acceptedPromptLink()).toBeNull();
    vi.useRealTimers();
    await vi.waitFor(() => expect(toasts).toHaveBeenCalledTimes(1));
  });

  it("leaves an explicit choice alone when the draft remounts", () => {
    const view = draft();
    handToDraft({ target, link: link({ harness: "claude_code", model: "shared" }) });
    renderHook(() => useAcceptedPromptLink(view)).unmount();
    const next = draft({ harness: "codex", pickedModel: "mine", setText: view.setText });
    renderHook(() => useAcceptedPromptLink(next));
    expect(view.setText).toHaveBeenCalledTimes(1);
    expect(next.setHarness).not.toHaveBeenCalled();
    expect(next.setModel).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
  });

  it("gives way to a harness the person picks meanwhile", () => {
    let view = draft();
    handToDraft({ target, link: link({ harness: "codex", model: "gpt-x" }) });
    const { rerender } = renderHook(() => useAcceptedPromptLink(view));
    view = draft({ harness: "codex" });
    rerender();
    view = draft({ harness: "claude_code" });
    rerender();
    expect(view.setHarness).not.toHaveBeenCalled();
    expect(acceptedPromptLink()).toBeNull();
  });
});
