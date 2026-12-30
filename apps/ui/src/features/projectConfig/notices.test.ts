/** A notice about a run on a computer that is no longer in front, or gone (ADR-321). */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectActionRun } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { ensureNamespaces } from "@/lib/i18n";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";

type Toast = { title: string; description?: string; action?: { label: string; onClick(): void } };

const world = vi.hoisted(() => ({
  front: "machine:a",
  clients: {} as Record<string, object | undefined>,
  owners: {} as Record<string, string>,
  threads: {} as Record<string, Record<string, { title: string }>>,
  toasts: [] as Toast[],
  opened: [] as string[],
  terminals: [] as unknown[],
  reviews: [] as unknown[][],
}));

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (machine: string) => world.clients[machine] ?? null,
  clientMachineKey: (client: object) =>
    Object.keys(world.clients).find((key) => world.clients[key] === client) ?? null,
  closeNewThread: vi.fn(),
  collapsePreview: vi.fn(),
  frontMachine: () => world.front,
  getState: () => ({
    machines: { "machine:a": { name: "studio" }, "machine:b": { name: "nova" } },
    ui: { route: { kind: "thread", threadId: "t_1" }, selectedThreadId: "t_1" },
  }),
  // Opening another computer's thread brings that computer to the front.
  openThread: (id: string) => {
    world.opened.push(id);
    world.front = id.split("@@")[1] ?? world.front;
  },
  setUi: vi.fn(),
  sliceFor: (machine: string) => ({ threads: world.threads[machine] ?? {} }),
}));
vi.mock("@/hooks/use-inbox-input", () => ({
  machineName: (key: string, name?: string) => name ?? key,
}));
vi.mock("@/lib/toast", () => ({
  pushToast: (toast: Toast) => world.toasts.push(toast),
  dismissToast: vi.fn(),
}));
vi.mock("../terminal/attachQueue", () => ({
  showTerminal: (attach: unknown) => world.terminals.push(attach),
}));
vi.mock("./store", () => ({ openReview: (...args: unknown[]) => world.reviews.push(args) }));

import { noticeProjectActionRun, resetNoticesForTests } from "./notices";
import { type Place, placeOf } from "./runs";

await ensureNamespaces(["thread", "shell"]);

const run = (patch: Partial<ProjectActionRun> = {}): ProjectActionRun => ({
  run_id: "run_1",
  host: "host_studio",
  thread_id: "t_1",
  action: "Setup",
  command: "bun install",
  trigger: "worktree_create",
  cwd: "/work",
  terminal_id: "term_1",
  started_at: "2026-01-01T00:00:00Z",
  exit: { status: 1, signal: null, at: "2026-01-01T00:01:00Z" },
  ...patch,
});
const { exit: _exit, ...unfinished } = run();
const skipped: ProjectActionRun = { ...unfinished, skipped: "untrusted" };
const press = () => world.toasts[0]?.action?.onClick();
const [first, second] = [{ id: "a" }, { id: "b" }];
const on = (client: object) => placeOf(client as ReinClient) as Place;

beforeEach(() => {
  world.front = "machine:a";
  world.clients = { "machine:a": first, "machine:b": second };
  world.owners = { "machine:a": "machine:a", "machine:b": "machine:b" };
  world.threads = {
    "machine:a": { t_1: { title: "The first one's thread" } },
    "machine:b": { t_1: { title: "The second one's thread" } },
  };
  for (const list of [world.toasts, world.opened, world.terminals, world.reviews]) list.length = 0;
  setKeptHosts({
    ofComputer: (machine: string) => world.owners[machine] ?? null,
    front: () => world.front,
  } as unknown as KeptHosts);
});
afterEach(() => {
  resetNoticesForTests();
  setKeptHosts(null);
});

describe("a notice about a run, once another computer is in front", () => {
  it("shows the output on the run's own computer, not that of a thread with the same id", () => {
    noticeProjectActionRun(run(), on(first));
    expect(world.toasts[0]?.description).toBe("The first one's thread");
    world.front = "machine:b";
    press();
    expect(world.opened).toEqual(["t_1@@machine:a"]);
    expect(world.front).toBe("machine:a");
    expect(world.terminals).toEqual([{ threadId: "t_1", terminalId: "term_1", label: "Setup" }]);
  });

  it("reviews the file of the run's own computer, and names that one", () => {
    noticeProjectActionRun(skipped, on(first));
    world.front = "machine:b";
    press();
    expect(world.reviews).toEqual([
      [{ host: "host_studio", path: "/work", client: first, computer: "studio" }],
    ]);
  });

  it("is not given for a computer whose place another one took before it could be", () => {
    const place = on(first);
    world.owners["machine:a"] = "machine:d";
    noticeProjectActionRun(run(), place);
    noticeProjectActionRun(skipped, place);
    expect(world.toasts).toEqual([]);
  });

  it("counts the skips of each computer on its own", () => {
    noticeProjectActionRun(skipped, on(first));
    noticeProjectActionRun({ ...skipped, run_id: "run_2" }, on(second));
    const [one, two] = world.toasts;
    expect(world.toasts).toHaveLength(2);
    expect(two?.title).toBe(one?.title);
    expect(two?.description).toBe("The second one's thread");
  });

  it.each([
    ["was removed", () => delete world.clients["machine:a"]],
    ["gave its place to another pairing", () => (world.owners["machine:a"] = "machine:c")],
  ])("says that it is not connected where that computer %s", (_how, leave) => {
    noticeProjectActionRun(run(), on(first));
    noticeProjectActionRun(skipped, on(first));
    world.front = "machine:b";
    leave();
    for (const { action } of [...world.toasts]) action?.onClick();
    expect([world.opened, world.terminals, world.reviews]).toEqual([[], [], []]);
    expect(world.toasts).toHaveLength(4);
    expect(world.toasts.at(-1)?.action).toBeUndefined();
  });
});
