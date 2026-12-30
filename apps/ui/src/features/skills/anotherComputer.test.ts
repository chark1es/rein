/** Skills when another computer comes to the front that has the same host name (ADR-321). */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ClientRequest, ResponseBody, SkillInventory, SkillSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";

const front = vi.hoisted(() => {
  const ready = new Set<() => void>();
  return {
    computer: "paired:a",
    replaced: new Set<(client: unknown) => void>(),
    ready,
    client: {
      computer: 1,
      onEvent: () => () => undefined,
      onReady: (listener: () => void) => {
        ready.add(listener);
        return () => ready.delete(listener);
      },
      request: async (_body: ClientRequest): Promise<unknown> => undefined,
    },
    toasts: [] as { description?: string }[],
  };
});

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  getClient: () => front.client,
  pushToast: (toast: { description?: string }) => front.toasts.push(toast),
  onClientChange: (listener: (client: unknown) => void) => {
    front.replaced.add(listener);
    return () => front.replaced.delete(listener);
  },
}));

import { getState, store } from "@/lib/store/appStore";
import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";
import {
  changeSkills,
  ensureSkillEvents,
  getSkillsState,
  loadSkills,
  reportKey,
  resetSkillsStore,
  setSkillOn,
  setSkillsRequesterForTests,
  stopSkillEvents,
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
  front.client.computer = 1;
  setKeptHosts({ ofComputer: () => front.computer, front: () => "local" } as unknown as KeptHosts);
  resetSkillsStore();
  front.toasts.length = 0;
  store.setState({
    ...getState(),
    localHostId: "atlas",
    machines: {
      local: {
        key: "local",
        name: "Desk upstairs",
        kind: "local",
        machineId: null,
        alwaysOn: null,
      },
    },
  });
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
    // A refusal is said, and of which computer.
    const said = front.toasts.map(({ description }) => description);
    if (how === "refuses") expect(said).toEqual([expect.stringContaining("On Desk upstairs.")]);
    else expect(said).toEqual([]);
  });

  it("is not shown the list that was read before Skills was ever opened", async () => {
    // The sidebar and Settings read it too, and follow no connection.
    stopSkillEvents();
    let isStuck = false;
    setSkillsRequesterForTests(async (request) => {
      if (request.type !== "skills_list") return { type: "skill_conflicts", conflicts: [] };
      if (isStuck) return new Promise<ResponseBody>(() => undefined);
      return has(skill("1", "of the first"));
    });
    await loadSkills();
    expect(names()).toEqual(["of the first"]);
    front.computer = "paired:b";
    expect(names()).toBeUndefined();
    isStuck = true;
    void loadSkills();
    expect(names()).toBeUndefined();
    expect(getSkillsState().loading).toBe(true);
    // Nothing can be changed by the list of the other one.
    expect(await setSkillOn("1", false)).toBe(false);
  });

  it("leaves no report behind of a computer that has gone", async () => {
    let refuse: () => void = () => undefined;
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") return has(skill("1", "review"));
      if (request.type === "skills_remove") {
        await new Promise<void>((resolve) => {
          refuse = resolve;
        });
        throw new Error("Busy");
      }
      return { type: "skill_conflicts", conflicts: [] };
    });
    await loadSkills();
    const change = changeSkills("remove", ["1"]);
    tellThreadsForgotten(() => true);
    refuse();
    expect(await change).toBeNull();
    expect(getSkillsState().bulkReports.size).toBe(0);
  });
});

describe("another computer that answers at the same address", () => {
  const five = ["1", "2", "3", "4", "5"].map((id) => skill(id, `skill ${id}`));

  it("gets no request of a removal that began with the one before it", async () => {
    const removed: string[] = [];
    let go: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      go = resolve;
    });
    front.client.request = async (body) => {
      if (body.type === "skills_list") return has(...five);
      if (body.type !== "skills_remove") return { type: "skill_conflicts", conflicts: [] };
      removed.push(body.skill_id);
      await gate;
      return { type: "ack" };
    };
    await loadSkills();
    const change = changeSkills(
      "remove",
      five.map(({ id }) => id),
    );
    // Four go at a time.
    expect(removed).toEqual(["1", "2", "3", "4"]);
    front.client.computer = 2;
    go();
    const result = await change;
    expect(removed).toEqual(["1", "2", "3", "4"]);
    expect(result?.failures.map(({ id, error }) => [id, error.message])).toEqual([
      ["5", "Another computer answers there now, so nothing was sent."],
    ]);
  });

  it("is shown nothing of the list before it", async () => {
    front.client.request = async (body) =>
      body.type === "skills_list"
        ? has(skill("1", front.client.computer === 1 ? "of the first" : "of the second"))
        : { type: "skill_conflicts", conflicts: [] };
    await loadSkills();
    expect(names()).toEqual(["of the first"]);
    front.client.computer = 2;
    for (const listener of front.ready) listener();
    expect(names()).toBeUndefined();
    await vi.waitFor(() => expect(names()).toEqual(["of the second"]));
  });
});
