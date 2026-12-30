/** Skills when another computer comes to the front that has the same host name (ADR-321). */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ResponseBody, SkillInventory, SkillSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";

const front = vi.hoisted(() => ({
  computer: "paired:a",
  replaced: new Set<(client: unknown) => void>(),
  client: { onEvent: () => () => undefined, onReady: () => () => undefined },
}));

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => front.client,
  onClientChange: (listener: (client: unknown) => void) => {
    front.replaced.add(listener);
    return () => front.replaced.delete(listener);
  },
}));

import { getState, store } from "@/lib/store/appStore";
import {
  changeSkills,
  ensureSkillEvents,
  getSkillsState,
  loadSkills,
  reportKey,
  resetSkillsStore,
  setSkillOn,
  setSkillsRequesterForTests,
} from "./store";

await ensureNamespaces(["library"]);

const skill = (id: string, name: string) =>
  ({
    id,
    name,
    installs: [],
    conflicts: 0,
    updated_at: "2026-01-01T00:00:00Z",
  }) as unknown as SkillSummary;
const has = (...skills: SkillSummary[]) =>
  ({
    type: "skills",
    inventory: { skills, harnesses: [], disabled: [], duplicates: [], twins: [] },
  }) as unknown as ResponseBody & { inventory: SkillInventory };

/** Another computer is brought to the front, whose host has the same name. */
function bring(computer: string): void {
  front.computer = computer;
  for (const listener of front.replaced) listener(front.client);
}

const names = () => getSkillsState().inventory?.skills.map(({ name }) => name);

beforeEach(() => {
  front.computer = "paired:a";
  setKeptHosts({ ofComputer: () => front.computer, front: () => "local" } as unknown as KeptHosts);
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
  ensureSkillEvents();
});
afterEach(() => {
  setSkillsRequesterForTests(null);
  resetSkillsStore();
  setKeptHosts(null);
});

describe("another computer of the same host name", () => {
  it("is not shown what the first one refused", async () => {
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") return has(skill("1", "review"));
      if (request.type === "skills_remove") throw new Error("Busy");
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    await changeSkills("remove", ["1"]);
    const report = () => getSkillsState().bulkReports.get(reportKey("atlas"));
    expect(report()?.failures).toHaveLength(1);
    bring("paired:b");
    await loadSkills();
    expect(report()).toBeUndefined();
    // It is still there for the one it is about.
    bring("paired:a");
    expect(report()?.failures).toHaveLength(1);
  });

  it.each(["answers", "refuses"])("keeps its own list when the first one %s late", async (how) => {
    let finish: () => void = () => undefined;
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") {
        return has(skill("1", front.computer === "paired:a" ? "of the first" : "of the second"));
      }
      if (request.type === "skills_set_on") {
        await new Promise<void>((resolve) => {
          finish = resolve;
        });
        if (how === "refuses") throw new Error("Busy");
        return { type: "skill_added", skill: skill("1", "of the first") };
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const change = setSkillOn("1", false);
    bring("paired:b");
    await loadSkills();
    expect(names()).toEqual(["of the second"]);
    finish();
    expect(await change).toBe(false);
    expect(names()).toEqual(["of the second"]);
  });
});
