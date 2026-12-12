import { expect, test } from "vitest";
import { cn } from "./utils";

test("cn merges conditional classes", () => {
  expect(cn("px-2", false, "py-1", undefined)).toBe("px-2 py-1");
});

test("cn resolves conflicting tailwind classes in favour of the last", () => {
  expect(cn("px-2", "px-4")).toBe("px-4");
});

test("type roles survive a text color and can be overridden by another size", () => {
  expect(cn("text-dialog", "text-foreground")).toBe("text-dialog text-foreground");
  expect(cn("text-dialog text-muted-foreground", "text-lg")).toBe("text-muted-foreground text-lg");
});
