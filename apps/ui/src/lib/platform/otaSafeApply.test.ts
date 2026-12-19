import { afterEach, describe, expect, it } from "vitest";

import {
  composing,
  holdBusy,
  noteHandOff,
  OTA_APPLY_AWAY_MS,
  resetSafeApplyForTests,
  watchSafeApply,
} from "./otaSafeApply";

function page() {
  const target = new EventTarget();
  const doc = Object.assign(target, {
    visibilityState: "visible" as DocumentVisibilityState,
    activeElement: null as Element | null,
  });
  const show = (state: "visible" | "hidden") => {
    doc.visibilityState = state;
    doc.dispatchEvent(new Event("visibilitychange"));
  };
  return { doc, show };
}

function setup() {
  const { doc, show } = page();
  let clock = 1_000_000;
  let applied = 0;
  const stop = watchSafeApply({
    document: doc as unknown as Document,
    apply: () => {
      applied += 1;
    },
    now: () => clock,
  });
  const away = (ms: number) => {
    show("hidden");
    clock += ms;
    show("visible");
  };
  return { doc, away, applied: () => applied, stop };
}

afterEach(() => resetSafeApplyForTests());

describe("applying a downloaded interface at a safe return", () => {
  it("applies on a return after the app was away long enough, never on a short trip", () => {
    const { away, applied, stop } = setup();
    away(OTA_APPLY_AWAY_MS - 1);
    expect(applied()).toBe(0);
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
    stop();
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
  });

  it("waits while an upload is under way", () => {
    const { away, applied } = setup();
    const release = holdBusy();
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);
    release();
    release();
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
  });

  it("waits while the person has something typed in a focused field", () => {
    const { doc, away, applied } = setup();
    doc.activeElement = { tagName: "TEXTAREA", value: "half a reply" } as unknown as Element;
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);
    doc.activeElement = { tagName: "TEXTAREA", value: "  " } as unknown as Element;
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
  });

  it("skips the return from a sign-in browser or a file picker", () => {
    const { doc, away, applied } = setup();
    noteHandOff();
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);

    const picker = Object.assign(new EventTarget(), { tagName: "INPUT", type: "file" });
    const click = new Event("click");
    Object.defineProperty(click, "target", { value: picker });
    doc.dispatchEvent(click);
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);

    // The hand-off covers one return only.
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
  });

  it("tells a field with typed text from an empty or non-text one", () => {
    expect(composing(null)).toBe(false);
    expect(composing({ tagName: "INPUT", type: "text", value: "x" } as unknown as Element)).toBe(
      true,
    );
    expect(
      composing({ tagName: "INPUT", type: "checkbox", value: "on" } as unknown as Element),
    ).toBe(false);
    expect(composing({ tagName: "DIV", isContentEditable: true, textContent: "hi" } as never)).toBe(
      true,
    );
    expect(composing({ tagName: "BUTTON" } as unknown as Element)).toBe(false);
  });
});
