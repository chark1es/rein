import { describe, expect, it } from "vitest";

import { languageLabel } from "./language";

describe("languageLabel", () => {
  it("names a known extension and leaves others as plain text", () => {
    expect(languageLabel("src/main.RS")).toBe("Rust");
    expect(languageLabel("notes.txt")).toBeNull();
    expect(languageLabel(null)).toBeNull();
  });

  it("never reads Object.prototype for a file named after one of its keys", () => {
    // `LANGUAGES["__proto__"]` is Object.prototype; drawn as a label, it
    // crashed the editor and, with no boundary, the whole app.
    for (const name of ["x.__proto__", "x.constructor", "x.toString", "x.hasOwnProperty"]) {
      expect(languageLabel(name)).toBeNull();
    }
  });
});
