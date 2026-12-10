import { describe, expect, it } from "vitest";

import {
  fileBasename,
  isImagePath,
  keepLocalUrls,
  labelIsThePath,
  parseLocalRef,
  workspaceRelative,
} from "./fileRefs";

describe("local paths in an agent's Markdown (ADR-128)", () => {
  it("reads POSIX, Windows and file:// paths", () => {
    expect(parseLocalRef("/tmp/shot.png")).toEqual({ path: "/tmp/shot.png", absolute: true });
    expect(parseLocalRef("C:\\Users\\me\\shot.png")).toEqual({
      path: "C:\\Users\\me\\shot.png",
      absolute: true,
    });
    expect(parseLocalRef("C:/Users/me/shot.png")?.path).toBe("C:/Users/me/shot.png");
    expect(parseLocalRef("<C:\\Users\\me\\My Shots\\a.png>")?.path).toBe(
      "C:\\Users\\me\\My Shots\\a.png",
    );
    expect(parseLocalRef("file:///tmp/a%20b.png")?.path).toBe("/tmp/a b.png");
    expect(parseLocalRef("file:///C:/Users/me/a.png")?.path).toBe("C:/Users/me/a.png");
    expect(parseLocalRef("file://localhost/tmp/a.png")?.path).toBe("/tmp/a.png");
  });

  it("reads :line, :line:col, #L42 and #L42-L50", () => {
    expect(parseLocalRef("/repo/src/a.ts:42")).toEqual({
      path: "/repo/src/a.ts",
      absolute: true,
      line: 42,
    });
    expect(parseLocalRef("/repo/src/a.ts:42:7")).toMatchObject({ line: 42, column: 7 });
    expect(parseLocalRef("/repo/src/a.ts#L42")).toMatchObject({ path: "/repo/src/a.ts", line: 42 });
    expect(parseLocalRef("/repo/src/a.ts#L42-L50")).toMatchObject({ line: 42 });
    expect(parseLocalRef("/repo/src/a.ts#L42C3")).toMatchObject({ line: 42, column: 3 });
    expect(parseLocalRef("C:\\repo\\a.ts:12")).toMatchObject({ path: "C:\\repo\\a.ts", line: 12 });
    expect(parseLocalRef("file:///repo/a.ts#L9")).toMatchObject({ path: "/repo/a.ts", line: 9 });
  });

  it("reads workspace-relative paths", () => {
    expect(parseLocalRef("src/a.ts")).toEqual({ path: "src/a.ts", absolute: false });
    expect(parseLocalRef("./a.ts:3")).toMatchObject({ path: "./a.ts", line: 3 });
    expect(parseLocalRef("README.md")).toMatchObject({ path: "README.md" });
  });

  it("leaves web addresses, anchors, shares and home paths as links", () => {
    for (const href of [
      "https://example.com/a.png",
      "http://x/a",
      "//cdn.example.com/a.png",
      "mailto:me@example.com",
      "javascript:alert(1)",
      "#heading",
      "\\\\server\\share\\a.png",
      "file://server/share/a.png",
      "~/a.png",
      "example.com",
      "example.com/docs",
      "",
    ]) {
      expect(parseLocalRef(href), href).toBeNull();
    }
  });

  it("finds the workspace-relative path in either spelling", () => {
    const posix = parseLocalRef("/work/repo/src/a.ts:4");
    expect(posix && workspaceRelative(posix, "/work/repo")).toBe("src/a.ts");
    const windows = parseLocalRef("c:/Work/Repo/src/a.ts");
    expect(windows && workspaceRelative(windows, "C:\\work\\repo")).toBe("src/a.ts");
    const outside = parseLocalRef("/tmp/a.ts");
    expect(outside && workspaceRelative(outside, "/work/repo")).toBeNull();
    const sibling = parseLocalRef("/work/repo-two/a.ts");
    expect(sibling && workspaceRelative(sibling, "/work/repo")).toBeNull();
    const relative = parseLocalRef("./src/a.ts");
    expect(relative && workspaceRelative(relative, "/work/repo")).toBe("src/a.ts");
    const climbing = parseLocalRef("../other/a.ts");
    expect(climbing && workspaceRelative(climbing, "/work/repo")).toBeNull();
  });

  it("names a raw-path link by its file", () => {
    const ref = parseLocalRef("/repo/src/http.ts:42");
    if (!ref) throw new Error("parse");
    expect(labelIsThePath("/repo/src/http.ts:42", ref)).toBe(true);
    expect(labelIsThePath("http.ts:42", ref)).toBe(true);
    expect(labelIsThePath("src/http.ts", ref)).toBe(true);
    expect(labelIsThePath("the HTTP client", ref)).toBe(false);
    expect(labelIsThePath("http.ts:7", ref)).toBe(false);
    expect(fileBasename("C:\\a\\b.png")).toBe("b.png");
    expect(isImagePath("/a/B.PNG")).toBe(true);
    expect(isImagePath("/a/b.ts")).toBe(false);
  });

  it("keeps local URLs that react-markdown would empty, and nothing unsafe", () => {
    expect(keepLocalUrls("C:\\Users\\me\\a.png")).toBe("C:\\Users\\me\\a.png");
    expect(keepLocalUrls("file:///tmp/a.png")).toBe("file:///tmp/a.png");
    expect(keepLocalUrls("/tmp/a.png")).toBe("/tmp/a.png");
    expect(keepLocalUrls("javascript:alert(1)")).toBe("");
    expect(keepLocalUrls("https://example.com")).toBe("https://example.com");
  });
});

describe("destinations as micromark hands them over", () => {
  it("reads a percent-encoded drive path and decodes it for the daemon", async () => {
    const { destinationForDaemon } = await import("./fileRefs");
    expect(parseLocalRef("C:%5CUsers%5Cme%5C.cache%5Cshot.png")?.path).toBe(
      "C:\\Users\\me\\.cache\\shot.png",
    );
    expect(keepLocalUrls("C:%5CUsers%5Cme%5Cshot.png")).toBe("C:%5CUsers%5Cme%5Cshot.png");
    expect(destinationForDaemon("C:%5CUsers%5Cme%5CMy%20Shots%5Ca.png")).toBe(
      "C:\\Users\\me\\My Shots\\a.png",
    );
    expect(destinationForDaemon("/tmp/a%20b.png")).toBe("/tmp/a b.png");
    expect(destinationForDaemon("file:///tmp/a%20b.png")).toBe("file:///tmp/a%20b.png");
  });
});
