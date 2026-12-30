// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import type { ClientRequest, ProjectConfigOverrides, ProjectConfigView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";

import { saveProjectOverrides } from "./ProjectConfigSettings";

const folder = { host: "host_1", path: "/work/api" };

/** A computer that takes the overrides whole, as every daemon so far does. */
function computer(overrides: Record<string, unknown>) {
  const at = { overrides };
  const view = () => ({ ...folder, overrides: at.overrides }) as unknown as ProjectConfigView;
  const client = {
    request: async (request: ClientRequest) => {
      if (request.type === "set_project_config_overrides") at.overrides = request.overrides;
      return { type: "project_config", view: view() };
    },
  } as unknown as ReinClient;
  return { at, client };
}

describe("one project override", () => {
  it("is saved over what another device set since, in either order", async () => {
    const edits: Partial<ProjectConfigOverrides>[] = [
      { base_branch: "develop" },
      { submodules: "none" },
    ];
    for (const order of [edits, [...edits].reverse()]) {
      const { at, client } = computer({});
      // Both devices still show the empty view they opened with.
      for (const patch of order) await saveProjectOverrides(folder, patch, {}, client);
      expect(at.overrides).toEqual({ base_branch: "develop", submodules: "none" });
    }
  });

  it("inherits again alone, and leaves a setting of a newer version", async () => {
    const { at, client } = computer({ base_branch: "develop", submodules: "none", later: 1 });
    const from = { base_branch: "develop", submodules: "none" } as const;
    await saveProjectOverrides(folder, { submodules: undefined }, from, client);
    expect(at.overrides).toEqual({ base_branch: "develop", later: 1 });
    await saveProjectOverrides(folder, { base_branch: "" }, from, client);
    expect(at.overrides).toEqual({ later: 1 });
  });

  it("is not saved over the same one from another device, until that is what it began from", async () => {
    const { at, client } = computer({ base_branch: "theirs" });
    const patch = { base_branch: "mine" };
    const first = await saveProjectOverrides(folder, patch, { base_branch: "main" }, client);
    expect(first).toEqual({ saved: false, conflict: { base_branch: "theirs" } });
    expect(at.overrides).toEqual({ base_branch: "theirs" });
    // Changed once more before the answer: another question.
    at.overrides = { base_branch: "newer" };
    const again = await saveProjectOverrides(folder, patch, first.conflict ?? {}, client);
    expect(again.conflict).toEqual({ base_branch: "newer" });
    expect(await saveProjectOverrides(folder, patch, again.conflict ?? {}, client)).toEqual({
      saved: true,
    });
    expect(at.overrides).toEqual({ base_branch: "mine" });
  });

  it("asks nothing when both devices chose the same", async () => {
    const { client } = computer({ submodules: "none" });
    expect(await saveProjectOverrides(folder, { submodules: "none" }, {}, client)).toEqual({
      saved: true,
    });
  });
});
