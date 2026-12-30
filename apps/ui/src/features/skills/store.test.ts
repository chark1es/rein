import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ResponseBody, SkillConflict, SkillInventory, SkillSource, SkillSummary } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { lastToast } from "@/test/toasts";
import {
  actOnDisabledSkill,
  addSkill,
  applySkillEvent,
  changeSkills,
  getSkillsState,
  isSkillOn,
  loadSkills,
  removeSkill,
  reportKey,
  resetSkillsStore,
  resolveSkillConflict,
  resolveSkillDuplicate,
  setManagedSkillsLabs,
  setSkillEnabled,
  setSkillOn,
  setSkillsManaged,
  setSkillsRequesterForTests,
  skillNeedsAttention,
} from "./store";

await ensureNamespaces(["library"]);

const source: SkillSource = { type: "local_folder", path: "/home/atlas/skills/review" };

function skill(patch: Partial<SkillSummary> = {}): SkillSummary {
  return {
    id: "skl_1",
    name: "review",
    description: "Review a diff before it lands.",
    version: "abc123",
    source,
    total_bytes: 4096,
    updated_at: "2026-11-13T10:00:00.000Z",
    installs: [
      {
        harness: "claude_code",
        installed: true,
        managed: true,
        enabled: true,
        version: "abc123",
        path: "/home/atlas/.claude/skills/review",
        from: null,
        seen: 1,
        copy_fallback: false,
      },
      {
        harness: "codex",
        installed: true,
        managed: true,
        enabled: true,
        version: "abc123",
        path: "/home/atlas/.codex/skills/review",
        from: null,
        seen: 1,
        copy_fallback: false,
      },
    ],
    conflicts: 0,
    skills_sh: null,
    ...patch,
  };
}

function inventory(skills: SkillSummary[] = [skill()]): SkillInventory {
  return {
    skills,
    harnesses: [
      {
        harness: "claude_code",
        detected: true,
        user_root: "/home/atlas/.claude/skills",
        project_root: ".claude/skills",
        also_reads: [],
        reads: ["/home/atlas/.claude/skills"],
      },
      {
        harness: "codex",
        detected: true,
        user_root: "/home/atlas/.codex/skills",
        project_root: ".codex/skills",
        also_reads: [],
        reads: ["/home/atlas/.codex/skills", "/home/atlas/.agents/skills"],
      },
    ],
    sync: null,
    managed: false,
    managed_labs: false,
    disabled: [],
    shared_root: "/home/atlas/.agents/skills",
    links: true,
    duplicates: [],
    twins: [],
  };
}

const conflict: SkillConflict = {
  id: "cnf_1",
  skill_id: "skl_1",
  name: "review",
  local_version: "abc123",
  remote_version: "def456",
  reason: "The shared copy changed while this skill was edited here.",
  detected_at: "2026-11-13T10:05:00.000Z",
};

function ok(response: ResponseBody): Promise<ResponseBody> {
  return Promise.resolve(response);
}

beforeEach(() => {
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  setSkillsRequesterForTests(null);
  vi.restoreAllMocks();
});

describe("Skills store", () => {
  it("loads the inventory and its conflicts together", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [conflict] }),
    );

    await loadSkills();

    expect(getSkillsState().inventory?.skills.map((entry) => entry.name)).toEqual(["review"]);
    expect(getSkillsState().conflicts).toHaveLength(1);
    expect(getSkillsState().checkedAt).not.toBeNull();
  });

  it("refuses to load before the daemon reports its host", async () => {
    store.setState({ ...getState(), localHostId: null });
    setSkillsRequesterForTests(() => ok({ type: "skills", inventory: inventory() }));

    await loadSkills();

    expect(getSkillsState().inventory).toBeNull();
    expect(getSkillsState().error?.message).toBe("The daemon has not reported its host yet.");
    expect(getSkillsState().errorAction).toBeNull();
  });

  it("keeps a failed list's error as sent and names the request as a kind", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.reject(new ReinRequestError(protoError("internal", "registry is locked", null)))
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );

    await loadSkills();

    expect(getSkillsState().error).toEqual({
      code: "internal",
      message: "registry is locked",
      hint: null,
    });
    expect(getSkillsState().errorAction).toBe("listSkills");

    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills({ force: true });
    expect(getSkillsState().error).toBeNull();
    expect(getSkillsState().errorAction).toBeNull();
  });

  it("flips a harness install immediately and rolls it back on rejection", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();

    const gate: { release?: (value: ResponseBody) => void } = {};
    setSkillsRequesterForTests(
      () =>
        new Promise((resolve) => {
          gate.release = resolve;
        }),
    );

    const pending = setSkillEnabled("skl_1", "codex", false);
    const optimistic = getSkillsState().inventory?.skills[0]?.installs.find(
      (entry) => entry.harness === "codex",
    );
    expect(optimistic?.enabled).toBe(false);
    expect(getSkillsState().pending["skl_1:codex"]).toBe(true);

    gate.release?.({ type: "skill_added", skill: skill() });
    await pending;
    expect(
      getSkillsState().inventory?.skills[0]?.installs.find((entry) => entry.harness === "codex")
        ?.enabled,
    ).toBe(true);
  });

  it("restores the row and says the switch moved back", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    setSkillsRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("forbidden", "Read-only folder.", null))),
    );

    const result = await setSkillEnabled("skl_1", "codex", false);

    expect(result).toBe(false);
    expect(
      getSkillsState().inventory?.skills[0]?.installs.find((entry) => entry.harness === "codex")
        ?.enabled,
    ).toBe(true);
    const toast = lastToast();
    expect(toast?.title).toBe("Couldn't disable review for Codex.");
    expect(toast?.description).toContain("The switch is back where it was.");
  });

  it("surfaces a secret-scan refusal without adding a row", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory([]) })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    setSkillsRequesterForTests(() =>
      Promise.reject(
        new ReinRequestError(
          protoError(
            "invalid_request",
            "This skill contains what looks like a credential.",
            "Remove the secret from every file and add the skill again. rein will not install it.",
          ),
        ),
      ),
    );

    const added = await addSkill({ source, harnesses: ["claude_code"] });

    expect(added).toBeNull();
    expect(getSkillsState().inventory?.skills).toHaveLength(0);
    const toast = lastToast();
    expect(toast?.title).toBe("Couldn't add that skill.");
    expect(toast?.description).toContain("rein will not install it");
  });

  it("restores the inventory when removal is refused", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    setSkillsRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("conflict", "A harness is using it.", null))),
    );

    const removed = await removeSkill("skl_1");

    expect(removed).toBe(false);
    expect(getSkillsState().inventory?.skills.map((entry) => entry.name)).toEqual(["review"]);
    expect(lastToast()?.description).toContain("still in the registry");
  });

  it("names the skill whose conflict could not be resolved", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [conflict] }),
    );
    await loadSkills();
    setSkillsRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("conflict", "Changed again.", null))),
    );

    expect(await resolveSkillConflict("cnf_1", "keep_local")).toBe(false);
    expect(lastToast()?.title).toBe("Couldn't resolve the conflict for review.");
  });

  it("records a sync status event as-is", () => {
    applySkillEvent({
      type: "sync_status",
      state: "offline",
      last_sync: null,
      pushed: 0,
      pulled: 0,
      conflicts: 0,
      etag: null,
      message: "The hub is unreachable.",
      hint: "Skills keep working locally; rein will retry.",
    });

    expect(getSkillsState().sync?.state).toBe("offline");
    expect(getSkillsState().sync?.hint).toContain("retry");
  });

  it("takes the daemon's live sign-in state from the inventory", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({
            type: "skills",
            inventory: {
              ...inventory(),
              sync: {
                state: "signed_out",
                last_sync: null,
                pushed: 0,
                pulled: 0,
                conflicts: 0,
                etag: null,
                message: null,
                hint: null,
              },
            },
          })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );

    await loadSkills();

    expect(getSkillsState().sync?.state).toBe("signed_out");
  });

  it("turns managed mode on with one explicit choice per folder", async () => {
    const sent: unknown[] = [];
    setSkillsRequesterForTests((request) => {
      sent.push(request);
      return ok({ type: "skills", inventory: { ...inventory(), managed: true } });
    });

    const choices = [
      { id: "mf_a", action: "import" as const },
      { id: "mf_b", action: "remove" as const },
    ];
    expect(await setSkillsManaged({ enabled: true, choices })).toBe(true);

    expect(sent).toEqual([{ type: "skills_set_managed", host: "atlas", enabled: true, choices }]);
    expect(getSkillsState().inventory?.managed).toBe(true);
  });

  it("fills fields an older daemon leaves out", async () => {
    const old = inventory() as unknown as Record<string, unknown>;
    delete old.managed;
    delete old.disabled;
    delete old.sync;
    old.harnesses = (old.harnesses as Array<Record<string, unknown>>).map(
      ({ also_reads: _drop, ...rest }) => rest,
    );
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: old as never })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );

    await loadSkills();

    const loaded = getSkillsState().inventory;
    expect(loaded?.managed).toBe(false);
    expect(loaded?.disabled).toEqual([]);
    expect(loaded?.harnesses.every((entry) => Array.isArray(entry.also_reads))).toBe(true);
  });

  it("says how many skills stayed aside when the mode goes off", async () => {
    setSkillsRequesterForTests(() =>
      ok({
        type: "skills",
        inventory: {
          ...inventory(),
          disabled: [
            {
              id: "sd_1",
              name: "lint",
              description: "",
              harnesses: ["claude_code"],
              original_path: "/home/atlas/.claude/skills/lint",
              link: false,
              disabled_at: "2026-12-05T10:00:00.000Z",
              imported_as: null,
              original_incomplete: false,
            },
          ],
        },
      }),
    );

    expect(await setSkillsManaged({ enabled: false })).toBe(true);
    expect(lastToast()?.title).toBe("1 skill stayed aside");
  });

  it("names the skill a disabled-skill action failed for", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({
            type: "skills",
            inventory: {
              ...inventory(),
              disabled: [
                {
                  id: "sd_1",
                  name: "lint",
                  description: "",
                  harnesses: ["claude_code"],
                  original_path: "/home/atlas/.claude/skills/lint",
                  link: false,
                  disabled_at: "2026-12-05T10:00:00.000Z",
                  imported_as: null,
                  original_incomplete: false,
                },
              ],
            },
          })
        : request.type === "skills_disabled_action"
          ? Promise.reject(
              new ReinRequestError(
                protoError("conflict", "lint cannot go back", "Bring it into rein"),
              ),
            )
          : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();

    expect(await actOnDisabledSkill("sd_1", "restore")).toBe(false);
    expect(lastToast()?.title).toBe("Couldn't restore lint.");
  });

  it("turns the managed-skills Labs switch on through the daemon", async () => {
    const sent: unknown[] = [];
    setSkillsRequesterForTests((request) => {
      sent.push(request);
      return ok({ type: "skills", inventory: { ...inventory(), managed_labs: true } });
    });

    expect(await setManagedSkillsLabs(true)).toBe(true);

    expect(sent).toEqual([{ type: "skills_set_managed_labs", host: "atlas", enabled: true }]);
    expect(getSkillsState().inventory?.managed_labs).toBe(true);
    expect(getSkillsState().pending.labs).toBeUndefined();
  });

  // One switch per skill (ADR-130): off moves at once and the daemon's
  // answer wins; a refusal puts the switch back and says why.
  it("turns a whole skill off at once and back on", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? ok({ type: "skills", inventory: inventory() })
        : ok({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    let resolve: (value: ResponseBody) => void = () => undefined;
    setSkillsRequesterForTests((request) => {
      expect(request).toMatchObject({ type: "skills_set_on", skill_id: "skl_1", on: false });
      return new Promise((done) => {
        resolve = done;
      });
    });
    const pending = setSkillOn("skl_1", false);
    const optimistic = getSkillsState().inventory?.skills[0];
    expect(optimistic && isSkillOn(optimistic)).toBe(false);
    expect(getSkillsState().pending["skl_1:on"]).toBe(true);
    const off = skill({
      installs: skill().installs.map((install) => ({
        ...install,
        enabled: false,
        installed: false,
        seen: 0,
      })),
    });
    resolve({ type: "skill_added", skill: off });
    expect(await pending).toBe(true);
    expect(getSkillsState().pending["skl_1:on"]).toBeUndefined();

    setSkillsRequesterForTests(() =>
      Promise.reject(new ReinRequestError(protoError("conflict", "The folder is busy.", null))),
    );
    expect(await setSkillOn("skl_1", true)).toBe(false);
    const after = getSkillsState().inventory?.skills[0];
    expect(after && isSkillOn(after)).toBe(false);
    expect(lastToast()?.title).toBe("Couldn't turn review on.");
  });

  it("marks a row that needs attention", () => {
    const base = inventory();
    expect(skillNeedsAttention(skill(), base)).toBe(false);
    const older = skill({
      installs: skill().installs.map((install) => ({ ...install, version: "old999" })),
    });
    expect(skillNeedsAttention(older, base)).toBe(true);
    const duplicated: SkillInventory = {
      ...base,
      duplicates: [
        { name: "review", skill_id: "skl_1", harnesses: ["codex"], places: [], same_version: true },
      ],
    };
    expect(skillNeedsAttention(skill(), duplicated)).toBe(true);
  });

  it("keeps one folder of a duplicate and takes the daemon's new inventory", async () => {
    const fixed = inventory();
    setSkillsRequesterForTests((request) => {
      expect(request).toMatchObject({
        type: "skills_resolve_duplicate",
        name: "review",
        keep_path: "/home/atlas/.agents/skills/review",
      });
      return ok({ type: "skills", inventory: fixed });
    });
    expect(await resolveSkillDuplicate("review", "/home/atlas/.agents/skills/review")).toBe(true);
    expect(getSkillsState().inventory?.duplicates).toEqual([]);
  });

  // R2 P2-C: a folder that could not go back is announced, not only logged.
  it("says where a set-aside folder went when it could not go back", () => {
    setSkillsRequesterForTests(() => new Promise<never>(() => undefined));
    applySkillEvent({
      type: "skill_folder_kept",
      host: "atlas",
      name: "notes",
      path: "/home/atlas/.claude/skills/notes",
    });
    const toast = lastToast();
    expect(toast?.title).toBe("notes is under Moved aside");
    expect(toast?.description).toContain("/home/atlas/.claude/skills/notes");
  });
});

describe("bulk changes", () => {
  const rows = Array.from({ length: 7 }, (_, i) => skill({ id: String(i), name: `skill-${i}` }));
  it("deduplicates IDs, rejects a double submission, and coalesces change events", async () => {
    let reads = 0;
    const writes: string[] = [];
    let current = rows;
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") {
        reads++;
        return { type: "skills", inventory: inventory(current) };
      }
      if (request.type === "skills_remove") {
        writes.push(request.skill_id);
        if (request.skill_id === "2")
          throw new ReinRequestError(protoError("forbidden", "Read-only folder."));
        current = current.filter((row) => row.id !== request.skill_id);
        applySkillEvent({ type: "skills_changed", host: "atlas", at: new Date().toISOString() });
        return { type: "ack" };
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const batch = changeSkills("remove", ["0", "1", "2", "0", "3"]);
    expect(await changeSkills("remove", ["0"])).toBeNull();
    const result = await batch;
    expect(result?.failures).toMatchObject([
      { id: "2", name: "skill-2", error: { message: "Read-only folder." } },
    ]);
    expect(result?.succeeded).toBe(3);
    expect(writes).toEqual(["0", "1", "2", "3"]);
    expect(reads).toBe(2);
    expect(getSkillsState().inventory?.skills.map((s) => s.id)).toEqual(["2", "4", "5", "6"]);
    expect(getSkillsState().bulkBusy).toBe(false);
  });

  it("keeps successful switches when another skill fails", async () => {
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") return { type: "skills", inventory: inventory(rows) };
      if (request.type === "skills_set_on") {
        if (request.skill_id === "1") throw new Error("Busy");
        return { type: "skill_added", skill: skill({ id: "0", installs: [] }) };
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const result = await changeSkills("disable", ["0", "1"]);
    expect(result?.failures.map((f) => f.id)).toEqual(["1"]);
    expect(getSkillsState().bulkReports.get(reportKey("atlas"))).toBe(result);
    expect(getSkillsState().inventory?.skills.map(isSkillOn)).toEqual([
      false,
      true,
      true,
      true,
      true,
      true,
      true,
    ]);
  });

  it("clears a computer's report when a retry succeeds", async () => {
    let refuse = true;
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") return { type: "skills", inventory: inventory(rows) };
      if (request.type === "skills_remove") {
        if (refuse) throw new Error("Busy");
        return { type: "ack" };
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    await changeSkills("remove", ["1"]);
    expect(getSkillsState().bulkReports.get(reportKey("atlas"))?.failures[0]?.id).toBe("1");
    refuse = false;
    await changeSkills("remove", ["1"]);
    expect(getSkillsState().bulkReports.has(reportKey("atlas"))).toBe(false);
  });

  it("does not let an older refresh put a removed row back", async () => {
    let reads = 0;
    let finishRefresh: (reply: ResponseBody) => void = () => {};
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") {
        reads++;
        if (reads === 2)
          return new Promise<ResponseBody>((resolve) => {
            finishRefresh = resolve;
          });
        return { type: "skills", inventory: inventory(reads === 1 ? rows : rows.slice(1)) };
      }
      if (request.type === "skills_remove") return { type: "ack" };
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const old = loadSkills({ force: true });
    await changeSkills("remove", ["0"]);
    finishRefresh({ type: "skills", inventory: inventory(rows) });
    await old;
    expect(reads).toBe(3);
    expect(getSkillsState().inventory?.skills.some((row) => row.id === "0")).toBe(false);
  });

  it("stops queuing changes after switching computers and ignores old replies", async () => {
    const writes: string[] = [];
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list")
        return {
          type: "skills",
          inventory: inventory(
            request.host === "atlas" ? rows : [skill({ id: "0", name: "other" })],
          ),
        };
      if (request.type === "skills_remove") {
        writes.push(request.host);
        await Promise.resolve();
        if (request.skill_id === "1") throw new Error("Busy");
        return { type: "ack" };
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const batch = changeSkills(
      "remove",
      rows.map((s) => s.id),
    );
    store.setState({ ...getState(), localHostId: "orion" });
    await loadSkills();
    await batch;
    expect(writes.length).toBeGreaterThan(0);
    expect(writes.length).toBeLessThan(rows.length);
    expect(new Set(writes)).toEqual(new Set(["atlas"]));
    expect(getSkillsState().inventory?.skills.map((s) => s.name)).toEqual(["other"]);
    expect(getSkillsState().bulkReports.has(reportKey("orion"))).toBe(false);
    expect(getSkillsState().bulkReports.get(reportKey("atlas"))?.failures[0]?.id).toBe("1");
  });
});
