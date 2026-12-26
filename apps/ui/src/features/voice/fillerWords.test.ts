// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import { fillersRemoved, removeFillers, setFillersRemoved } from "./fillerWords";

describe("removeFillers", () => {
  it.each([
    ["Um, fix the flaky test.", "Fix the flaky test."],
    ["fix um the uh test", "fix the test"],
    ["Rename it, um, then ship.", "Rename it, then ship."],
    ["fix the test, um.", "fix the test."],
    ["It works. Uh, mostly.", "It works. Mostly."],
    ["Um. Ship it.", "Ship it."],
    ["Um, uh... ship it", "Ship it"],
    ["um", ""],
  ])("cleans English %j", (heard, wanted) => {
    expect(removeFillers(heard, "en-US")).toBe(wanted);
  });

  it("leaves words that only look like fillers", () => {
    for (const text of [
      "The album has an umbrella",
      "uh-huh, that one",
      "Deploy to UM and UH",
      "I like it, well, mostly",
      "Um, iPhone",
    ]) {
      expect(removeFillers(text, "en")).toBe(text === "Um, iPhone" ? "iPhone" : text);
    }
  });

  it("keeps a sound that is a word in the spoken language", () => {
    expect(removeFillers("Treffen um acht, ähm, neun", "de")).toBe("Treffen um acht, neun");
    expect(removeFillers("preciso de um teste", "pt-BR")).toBe("preciso de um teste");
    // Nobody said which language it is: "um" may be a word.
    expect(removeFillers("um teste, uhm, novo", null)).toBe("um teste, novo");
  });

  it("works where words have no spaces", () => {
    expect(removeFillers("えーと、テストを直して", "ja")).toBe("テストを直して");
    expect(removeFillers("呃，修复测试", "zh-CN")).toBe("修复测试");
  });

  it("is on until this device turns it off", () => {
    expect(fillersRemoved()).toBe(true);
    setFillersRemoved(false);
    expect(fillersRemoved()).toBe(false);
    setFillersRemoved(true);
  });
});
