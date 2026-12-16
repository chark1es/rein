import { describe, expect, it } from "vitest";
import {
  COLLAPSE_SLACK,
  type PhoneRowMeasure,
  phoneRowExpanded,
  resizedCompactWidth,
  unwrappedWidth,
} from "./phoneComposer";

const LINE = 22;

function measure(overrides: Partial<PhoneRowMeasure>): PhoneRowMeasure {
  return {
    hasText: true,
    expanded: false,
    lineHeight: LINE,
    contentHeight: LINE,
    naturalWidth: 0,
    compactWidth: 170,
    ...overrides,
  };
}

describe("the phone composer's layout rule (ADR-165)", () => {
  it("keeps one row for one line of text and for an empty box", () => {
    expect(phoneRowExpanded(measure({}))).toBe(false);
    expect(phoneRowExpanded(measure({ hasText: false, contentHeight: LINE * 2 }))).toBe(false);
  });

  it("expands once the text takes more than a line and a half", () => {
    expect(phoneRowExpanded(measure({ contentHeight: LINE * 1.5 }))).toBe(false);
    expect(phoneRowExpanded(measure({ contentHeight: LINE * 2 }))).toBe(true);
  });

  it("stays expanded while one line would still wrap in the one-row slot", () => {
    // At full width the text is one line again, but 175 px of it would wrap
    // in a 170 px slot: collapsing would only expand it again.
    expect(phoneRowExpanded(measure({ expanded: true, naturalWidth: 175 }))).toBe(true);
    expect(
      phoneRowExpanded(measure({ expanded: true, naturalWidth: 170 - COLLAPSE_SLACK + 1 })),
    ).toBe(true);
  });

  it("collapses once the text fits the one-row slot with room to spare", () => {
    expect(phoneRowExpanded(measure({ expanded: true, naturalWidth: 170 - COLLAPSE_SLACK }))).toBe(
      false,
    );
    expect(phoneRowExpanded(measure({ expanded: true, naturalWidth: 40 }))).toBe(false);
  });

  it("never expands on width alone from one row: wrapping decides that", () => {
    expect(phoneRowExpanded(measure({ naturalWidth: 400 }))).toBe(false);
  });
});

describe("measuring the phone box's unwrapped width", () => {
  it("puts the box back where it was scrolled to", () => {
    // A browser scrolls a box squeezed to no width back to its first line.
    let scrollTop = 110;
    const style = { whiteSpace: "", width: "120px", minWidth: "", paddingInline: "" };
    const box = {
      style,
      get scrollTop() {
        return scrollTop;
      },
      set scrollTop(value: number) {
        scrollTop = value;
      },
      get scrollWidth() {
        scrollTop = 0;
        return style.whiteSpace === "pre" ? 240 : 120;
      },
    } as unknown as HTMLTextAreaElement;
    expect(unwrappedWidth(box)).toBe(240);
    expect(scrollTop).toBe(110);
    expect(style).toEqual({ whiteSpace: "", width: "120px", minWidth: "", paddingInline: "" });
  });
});

describe("the one-row slot after the box's width changes", () => {
  it("does nothing on the first look, an unchanged width or a layout switch", () => {
    expect(resizedCompactWidth(null, { width: 300, expanded: false }, 170)).toBeNull();
    expect(
      resizedCompactWidth({ width: 300, expanded: true }, { width: 300, expanded: true }, 170),
    ).toBeNull();
    // Switching layouts changes the box's width; that switch measured already.
    expect(
      resizedCompactWidth({ width: 170, expanded: false }, { width: 330, expanded: true }, 170),
    ).toBeNull();
  });

  it("moves the hidden slot with the row under wrapped text", () => {
    expect(
      resizedCompactWidth({ width: 330, expanded: true }, { width: 260, expanded: true }, 170),
    ).toBe(100);
    expect(
      resizedCompactWidth({ width: 260, expanded: true }, { width: 400, expanded: true }, 100),
    ).toBe(240);
    expect(
      resizedCompactWidth({ width: 330, expanded: true }, { width: 100, expanded: true }, 170),
    ).toBe(0);
  });

  it("measures again in the one row, where the slot is on screen", () => {
    expect(
      resizedCompactWidth({ width: 170, expanded: false }, { width: 120, expanded: false }, 170),
    ).toBe(170);
  });
});
