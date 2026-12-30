import { afterEach, describe, expect, it } from "vitest";

import {
  addBusyCheck,
  composing,
  holdBusy,
  noteHandOff,
  noteLinkArrived,
  OTA_APPLY_AWAY_MS,
  OTA_APPLY_DELAY_MS,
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

function setup(holdsWords?: () => boolean) {
  const { doc, show } = page();
  let clock = 1_000_000;
  let applied = 0;
  let timers: Array<{ run: () => void; ms: number; live: boolean }> = [];
  const stop = watchSafeApply({
    document: doc as unknown as Document,
    apply: () => {
      applied += 1;
    },
    now: () => clock,
    ...(holdsWords ? { holdsWords } : {}),
    schedule: (run, ms) => {
      const timer = { run, ms, live: true };
      timers.push(timer);
      return () => {
        timer.live = false;
      };
    },
  });
  /** Runs out the waits scheduled so far. */
  const tick = () => {
    const due = timers;
    timers = [];
    for (const timer of due) if (timer.live) timer.run();
  };
  /** Leaves for `ms` and comes back, without letting the short wait run out. */
  const comeBack = (ms: number) => {
    show("hidden");
    clock += ms;
    show("visible");
  };
  const away = (ms: number) => {
    comeBack(ms);
    tick();
  };
  const waits = () => timers.filter((timer) => timer.live).map((timer) => timer.ms);
  const advance = (ms: number) => {
    clock += ms;
  };
  return { doc, show, advance, away, comeBack, tick, waits, applied: () => applied, stop };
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

  it("waits while something unsaved lives only in this page", () => {
    const { away, applied } = setup();
    let unsaved = true;
    const remove = addBusyCheck(() => unsaved);
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);
    unsaved = false;
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
    remove();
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

  it("waits while words typed somewhere on the page are kept nowhere else", () => {
    let held = true;
    const { away, applied, stop } = setup(() => held);
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(0);
    held = false;
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
    stop();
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
    const interval = { tagName: "INPUT", type: "number", value: "15" };
    expect(composing(interval as unknown as Element)).toBe(true);
    expect(
      composing({ tagName: "INPUT", type: "checkbox", value: "on" } as unknown as Element),
    ).toBe(false);
    expect(composing({ tagName: "DIV", isContentEditable: true, textContent: "hi" } as never)).toBe(
      true,
    );
    expect(composing({ tagName: "BUTTON" } as unknown as Element)).toBe(false);
  });

  it("waits a moment after the return, and a link, a touch or hiding again cancels it", () => {
    const { doc, show, comeBack, tick, waits, applied } = setup();
    comeBack(OTA_APPLY_AWAY_MS);
    expect(waits()).toEqual([OTA_APPLY_DELAY_MS]);
    expect(applied()).toBe(0);
    // A pairing link or notification tap delivered just after the page showed.
    noteLinkArrived();
    tick();
    expect(applied()).toBe(0);

    comeBack(OTA_APPLY_AWAY_MS);
    doc.dispatchEvent(new Event("pointerdown"));
    tick();
    expect(applied()).toBe(0);

    comeBack(OTA_APPLY_AWAY_MS);
    show("hidden");
    tick();
    show("visible");
    expect(applied()).toBe(0);

    // Typing that started in the wait holds it too.
    comeBack(OTA_APPLY_AWAY_MS);
    doc.activeElement = { tagName: "TEXTAREA", value: "on my way" } as unknown as Element;
    tick();
    expect(applied()).toBe(0);
    doc.activeElement = null;

    comeBack(OTA_APPLY_AWAY_MS);
    tick();
    expect(applied()).toBe(1);
  });

  it("goes on being cancelled while what it applies has to wait", () => {
    for (const cancel of ["pointerdown", "keydown", "touchstart", "link", "hide", "busy"]) {
      const { doc, show } = page();
      let clock = 1_000_000;
      let run: () => void = () => undefined;
      let isStillSafe: () => boolean = () => false;
      const stop = watchSafeApply({
        document: doc as unknown as Document,
        apply: (asked) => {
          isStillSafe = asked;
          return new Promise(() => undefined);
        },
        now: () => clock,
        schedule: (then) => {
          run = then;
          return () => undefined;
        },
      });
      show("hidden");
      clock += OTA_APPLY_AWAY_MS;
      show("visible");
      run();
      expect(isStillSafe(), cancel).toBe(true);
      let release: () => void = () => undefined;
      if (cancel === "link") noteLinkArrived();
      else if (cancel === "hide") show("hidden");
      else if (cancel === "busy") release = holdBusy();
      else doc.dispatchEvent(new Event(cancel));
      expect(isStillSafe(), cancel).toBe(false);
      release();
      stop();
      resetSafeApplyForTests();
    }
  });

  it("marks the coming return when a link lands before the page shows, and nothing when in use", () => {
    const { show, advance, tick, away, applied } = setup();
    show("hidden");
    advance(OTA_APPLY_AWAY_MS);
    noteLinkArrived();
    show("visible");
    tick();
    expect(applied()).toBe(0);
    // A link while the person is already in the app marks no later return.
    noteLinkArrived();
    away(OTA_APPLY_AWAY_MS);
    expect(applied()).toBe(1);
  });
});
