import { describe, expect, it } from "vitest";
import {
  isWindowsPath,
  isWslPlatform,
  parseWslUncPath,
  translateWindowsPathForWsl,
  windowsDriveToWslPath,
  wslDistroFromPlatform,
} from "./wslPaths";

describe("wslPaths", () => {
  it("detects wsl:<distro> platforms", () => {
    expect(isWslPlatform("wsl:Ubuntu-24.04")).toBe(true);
    expect(isWslPlatform("linux")).toBe(false);
    expect(isWslPlatform(null)).toBe(false);
    expect(wslDistroFromPlatform("wsl:Debian")).toBe("Debian");
    expect(wslDistroFromPlatform("windows")).toBeNull();
  });

  it("translates Windows drive paths into /mnt/<drive>/...", () => {
    expect(translateWindowsPathForWsl("C:\\Users\\alice\\repo", "Ubuntu")).toBe(
      "/mnt/c/Users/alice/repo",
    );
    expect(translateWindowsPathForWsl("D:/Work/My App", "Ubuntu")).toBe("/mnt/d/Work/My App");
    expect(translateWindowsPathForWsl("C:\\", "Ubuntu")).toBe("/mnt/c");
    expect(translateWindowsPathForWsl("C:", null)).toBe("/mnt/c");
    expect(windowsDriveToWslPath("C:\\src", "/drives")).toBe("/drives/c/src");
  });

  it("translates \\\\wsl$ and \\\\wsl.localhost UNC paths", () => {
    expect(parseWslUncPath("\\\\wsl.localhost\\Ubuntu-24.04\\home\\alice\\code")).toEqual({
      distro: "Ubuntu-24.04",
      linuxPath: "/home/alice/code",
    });
    expect(
      translateWindowsPathForWsl("\\\\wsl.localhost\\Ubuntu-24.04\\home\\alice", "ubuntu-24.04"),
    ).toBe("/home/alice");
    expect(translateWindowsPathForWsl("\\\\wsl$\\Debian\\srv\\app", "Debian")).toBe("/srv/app");
    expect(translateWindowsPathForWsl("\\\\wsl.localhost\\Debian", "Debian")).toBe("/");
    expect(translateWindowsPathForWsl("//wsl$/Debian/etc/hosts", null)).toBe("/etc/hosts");
    // UNC path belonging to a different distro is left untouched.
    expect(translateWindowsPathForWsl("\\\\wsl$\\Ubuntu\\home\\alice", "Debian")).toBe(
      "\\\\wsl$\\Ubuntu\\home\\alice",
    );
  });

  it("leaves Linux paths and URLs unchanged", () => {
    expect(translateWindowsPathForWsl("/home/alice/repo", "Debian")).toBe("/home/alice/repo");
    expect(translateWindowsPathForWsl("~/code/rein", "Debian")).toBe("~/code/rein");
    expect(isWindowsPath("/home/alice")).toBe(false);
    expect(isWindowsPath("https://example.com")).toBe(false);
    expect(isWindowsPath("C:\\foo\\bar")).toBe(true);
    expect(isWindowsPath("\\\\wsl$\\Debian\\tmp")).toBe(true);
  });
});
