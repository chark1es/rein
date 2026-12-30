// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import type { ClientRequest, ProjectConfigOverrides, ProjectConfigView } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";

import { saveProjectOverrides } from "./ProjectConfigSettings";

const folder = { host: "host_1", path: "/work/api" };

/** An older computer that takes the overrides whole. */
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
  /** A computer that changes only the named fields; `refuse` answers as after another device. */
  function fieldComputer(overrides: ProjectConfigOverrides, refuse = false) {
    const sent: ClientRequest[] = [];
    const client = {
      projectOverrideFields: true,
      request: async (request: ClientRequest) => {
        sent.push(request);
        if (refuse && request.type === "set_project_config_overrides") {
          throw new ReinRequestError(protoError("conflict", "changed"));
        }
        return { type: "project_config", view: { ...folder, overrides } };
      },
    } as unknown as ReinClient;
    return { sent, client };
  }

  it("sends the edited field alone, with the value it had on screen", async () => {
    const { sent, client } = fieldComputer({ base_branch: "review", submodules: "recursive" });
    const from = { base_branch: "review", submodules: "recursive" } as const;
    await saveProjectOverrides(folder, { base_branch: "" }, from, client);
    // Absent from `overrides`: it inherits again. Nothing is read first.
    expect(sent).toEqual([
      {
        type: "set_project_config_overrides",
        ...folder,
        fields: ["base_branch"],
        overrides: {},
        expected_overrides: { base_branch: "review" },
      },
    ]);
  });

  it("asks about what another device set, and sends nothing again by itself", async () => {
    const { sent, client } = fieldComputer({ base_branch: "theirs" }, true);
    const patch = { base_branch: "mine" };
    const from = { base_branch: "main" };
    expect(await saveProjectOverrides(folder, patch, from, client)).toEqual({
      saved: false,
      conflict: { base_branch: "theirs" },
    });
    expect(sent.map((request) => request.type)).toEqual([
      "set_project_config_overrides",
      "get_project_config",
    ]);
  });

  it("merges with an older build that took its place before the edit was sent (ADR-325)", async () => {
    const at = { base_branch: "main", submodules: "recursive" } as Record<string, unknown>;
    const sent: ClientRequest[] = [];
    const client = {
      projectOverrideFields: true,
      request: async (request: ClientRequest) => {
        sent.push(request);
        if (request.type === "set_project_config_overrides" && request.fields) {
          throw new ReinRequestError(clientProto("unsupported", "guardUnsupported"));
        }
        return { type: "project_config", view: { ...folder, overrides: at } };
      },
    } as unknown as ReinClient;
    const from = { base_branch: "main" };
    expect(await saveProjectOverrides(folder, { base_branch: "mine" }, from, client)).toEqual({
      saved: true,
    });
    expect(sent.at(-1)).toEqual({
      type: "set_project_config_overrides",
      ...folder,
      overrides: { base_branch: "mine", submodules: "recursive" },
    });
  });

  it("sends an older computer neither the fields nor the values before", async () => {
    let edit: ClientRequest | undefined;
    const client = {
      request: async (request: ClientRequest) => {
        if (request.type === "set_project_config_overrides") edit = request;
        return { type: "project_config", view: { ...folder, overrides: { submodules: "none" } } };
      },
    } as unknown as ReinClient;
    await saveProjectOverrides(folder, { base_branch: "mine" }, {}, client);
    expect(edit).toEqual({
      type: "set_project_config_overrides",
      ...folder,
      overrides: { base_branch: "mine", submodules: "none" },
    });
  });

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
