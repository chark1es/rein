import { describe, expect, it } from "vitest";

import { sameFolder } from "./paths";

describe("sameFolder", () => {
  it("ignores a trailing separator", () => {
    expect(sameFolder("/work/app/", "/work/app")).toBe(true);
    expect(sameFolder("/work/app", "/work/api")).toBe(false);
  });

  it("compares Windows folders without case and with either slash", () => {
    expect(sameFolder("C:\\Work\\App", "c:/work/app/")).toBe(true);
    expect(sameFolder("\\\\server\\Share\\App\\", "\\\\SERVER\\share\\app")).toBe(true);
    expect(sameFolder("C:\\Work\\App", "C:\\Work\\Api")).toBe(false);
  });

  it("keeps the case of a Unix path", () => {
    expect(sameFolder("/work/App", "/work/app")).toBe(false);
  });
});
