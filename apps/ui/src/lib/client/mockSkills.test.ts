import { describe, expect, it, vi } from "vitest";

import type { SkillInventory, SkillSummary } from "@/gen";

import { createMockTransport } from "./mock";

/** Sends one request to the demo daemon and returns its `Ok` body. */
function harness() {
  const replies = new Map<number, unknown>();
  const transport = createMockTransport("default");
  transport.connect({
    onOpen: () => {},
    onMessage: (data) => {
      const frame = JSON.parse(data) as { kind: string; id?: number; result?: { Ok?: unknown } };
      if (frame.kind === "response" && frame.id !== undefined) {
        replies.set(frame.id, frame.result?.Ok);
      }
    },
    onClose: () => {},
    onError: () => {},
  });
  let next = 1;
  const request = async (body: Record<string, unknown>) => {
    const id = next++;
    transport.send(JSON.stringify({ id, body }));
    await vi.waitFor(() => expect(replies.has(id)).toBe(true));
    return replies.get(id);
  };
  return { request, close: () => transport.close() };
}

/** Every path the inventory shows for one skill. */
function paths(skill: SkillSummary): string[] {
  return skill.installs.flatMap((install) =>
    [install.path, install.from?.path].filter((path): path is string => Boolean(path)),
  );
}

describe("skills in the demo daemon", () => {
  // R1 P2-3: the demo ships to the site and demo mode; a placeholder in a
  // path would show there.
  it("names each skill's own folder in every path, before and after a change", async () => {
    const { request, close } = harness();
    const listed = (await request({ type: "skills_list", host: "atlas" })) as {
      inventory: SkillInventory;
    };
    const skills = listed.inventory.skills;
    expect(skills.length).toBeGreaterThan(0);
    for (const skill of skills) {
      for (const path of paths(skill)) {
        expect(path).not.toContain("SKILL_NAME");
        expect(path.endsWith(`/${skill.name}`), path).toBe(true);
      }
    }
    const first = skills[0] as SkillSummary;
    const off = (await request({
      type: "skills_set_on",
      host: "atlas",
      skill_id: first.id,
      on: false,
    })) as { skill: SkillSummary };
    expect(off.skill.installs.every((install) => !install.enabled)).toBe(true);
    const on = (await request({
      type: "skills_set_on",
      host: "atlas",
      skill_id: first.id,
      on: true,
    })) as { skill: SkillSummary };
    const one = (await request({
      type: "skills_set_enabled",
      host: "atlas",
      skill_id: first.id,
      harness: "codex",
      enabled: true,
    })) as { skill: SkillSummary };
    for (const skill of [on.skill, one.skill]) {
      for (const path of paths(skill)) {
        expect(path).not.toContain("SKILL_NAME");
        expect(path.endsWith(`/${first.name}`), path).toBe(true);
      }
    }
    close();
  });
});
