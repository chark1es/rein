import { describe, expect, it, vi } from "vitest";

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => {
    throw new Error("Settings reads each computer through its own client");
  },
  pushToast: vi.fn(),
  useApp: () => "online",
}));

const { configKey, getProjectConfigState, loadProjectConfig } = await import("./store");

/** A computer's daemon answering for one folder, with its own file hash. */
function computer(hash: string) {
  return {
    projectConfig: true,
    request: vi.fn(async (body: { host: string; path: string }) => ({
      type: "project_config",
      view: { host: body.host, path: body.path, hash, present: true, trust: "untrusted" },
    })),
  };
}

describe("project config entries for two computers", () => {
  it("keeps the same host id and folder on two computers apart, even read together", async () => {
    // Two Windows computers with the same WSL distro and checkout path.
    const desk = computer("desk-hash");
    const laptop = computer("laptop-hash");
    await Promise.all([
      loadProjectConfig("wsl-ubuntu", "/home/me/app", desk as never),
      loadProjectConfig("wsl-ubuntu", "/home/me/app", laptop as never),
    ]);
    const entries = getProjectConfigState().entries;
    expect(entries[configKey("wsl-ubuntu", "/home/me/app", desk as never)]?.view?.hash).toBe(
      "desk-hash",
    );
    expect(entries[configKey("wsl-ubuntu", "/home/me/app", laptop as never)]?.view?.hash).toBe(
      "laptop-hash",
    );
    expect(entries[configKey("wsl-ubuntu", "/home/me/app", desk as never)]?.loading).toBe(false);
  });
});
