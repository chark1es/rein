import { describe, expect, it } from "vitest";

import { composeTarget, copyKeyCommand, splitServer } from "./target";

describe("SSH destinations", () => {
  it("joins the fields and keeps aliases, ports and IPv6 as typed", () => {
    expect(composeTarget(" 192.0.2.10 ", " root ")).toBe("root@192.0.2.10");
    expect(composeTarget("192.0.2.10:2222", "root")).toBe("root@192.0.2.10:2222");
    expect(composeTarget("fe80::1", "me")).toBe("me@fe80::1");
    expect(composeTarget("buildbox", "")).toBe("buildbox");
    expect(composeTarget("me@box", "root")).toBe("me@box");
    expect(composeTarget("", "root")).toBe("");
  });

  it("splits only a whole user@host", () => {
    expect(splitServer(" me@box:2222 ")).toEqual({ username: "me", server: "box:2222" });
    for (const value of ["box", "me@", "@box", "a@b@c"]) expect(splitServer(value)).toBeNull();
  });

  it("never puts shell syntax in the command to paste", () => {
    expect(copyKeyCommand("me@box")).toBe("ssh-copy-id me@box");
    expect(copyKeyCommand("me@box:2222")).toBe("ssh-copy-id -p 2222 me@box");
    for (const value of ["", "box; id", "-oProxyCommand=x", "me@$(id)"]) {
      expect(copyKeyCommand(value)).toBe("ssh-copy-id user@host");
    }
  });
});
