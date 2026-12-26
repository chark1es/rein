import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ScopedResource } from "./resource";

/** One fake client per computer: each records what it was sent. */
const fake = vi.hoisted(() => {
  type Sent = { type: string; [key: string]: unknown };
  const clients: Record<string, { sent: Sent[]; request: (body: Sent) => Promise<unknown> }> = {};
  const toasts: { title: string; description?: string }[] = [];
  return { clients, toasts };
});

vi.mock("@/lib/store/appStore", () => ({
  clientFor: (key: string) => fake.clients[key] ?? null,
  sliceFor: () => ({ connection: { status: "online" } }),
  connectedMachines: () => Object.keys(fake.clients),
  pushToast: (toast: { title: string; description?: string }) => fake.toasts.push(toast),
  useApp: () => "",
}));

const { ensureNamespaces } = await import("@/lib/i18n");
await ensureNamespaces(["settings"]);

const { getSettingsScope, resetSettingsScope, resolveSettingsScope, setSettingsScope } =
  await import("./scope");
const { fieldView, loadScoped, resetScopedResourcesForTests, saveScoped, scopedValue } =
  await import("./resource");

type Settings = { days: number; keep: boolean };

const computer = (key: string, overrides: { online?: boolean; front?: boolean } = {}) => ({
  key,
  name: key,
  seed: key,
  online: overrides.online ?? true,
  front: overrides.front ?? false,
});

function serve(key: string, stored: Settings, refuse = false) {
  const client = {
    sent: [] as { type: string; [key: string]: unknown }[],
    request: async (body: { type: string; [key: string]: unknown }) => {
      client.sent.push(body);
      if (body.type === "set") {
        if (refuse) throw new Error("permission denied");
        Object.assign(stored, body.next as Settings);
      }
      return { ...stored };
    },
  };
  fake.clients[key] = client;
  return client;
}

const fakeResource = {
  id: "test-settings",
  supported: () => true,
  read: async (client: { request: (body: { type: string }) => Promise<unknown> }) =>
    (await client.request({ type: "get" })) as Settings,
  write: async (
    client: { request: (body: { type: string; next: Settings }) => Promise<unknown> },
    next: Settings,
  ) => (await client.request({ type: "set", next })) as Settings,
};
/** The fake clients stand in for ReinClient. */
const resource = fakeResource as unknown as ScopedResource<Settings>;

beforeEach(() => {
  for (const key of Object.keys(fake.clients)) delete fake.clients[key];
  fake.toasts.length = 0;
  resetScopedResourcesForTests();
  resetSettingsScope();
});

afterEach(() => resetSettingsScope());

describe("the Settings scope", () => {
  it("starts on All computers, keeps a choice across pages and resets when Settings is left", () => {
    expect(getSettingsScope()).toEqual({ kind: "all" });
    setSettingsScope({ kind: "computer", key: "orion", name: "orion" });
    // Moving to another Settings page reads the same store: the choice stays.
    expect(getSettingsScope()).toEqual({ kind: "computer", key: "orion", name: "orion" });
    resetSettingsScope();
    expect(getSettingsScope()).toEqual({ kind: "all" });
  });

  it("targets every online computer under All computers and names the rest", () => {
    const resolved = resolveSettingsScope({ kind: "all" }, [
      computer("atlas", { front: true }),
      computer("orion"),
      computer("buildbox", { online: false }),
    ]);
    expect(resolved.targets.map((entry) => entry.key)).toEqual(["atlas", "orion"]);
    expect(resolved.skipped.map((entry) => entry.key)).toEqual(["buildbox"]);
    // The values shown are the computer in front's.
    expect(resolved.representative?.key).toBe("atlas");
    expect(resolved.unreachable).toBeNull();
  });

  it("shows another computer's values when the one in front is not reached", () => {
    const resolved = resolveSettingsScope({ kind: "all" }, [
      computer("atlas", { front: true, online: false }),
      computer("orion"),
    ]);
    expect(resolved.representative?.key).toBe("orion");
  });

  it("narrows to the chosen computer alone", () => {
    const resolved = resolveSettingsScope({ kind: "computer", key: "orion", name: "orion" }, [
      computer("atlas", { front: true }),
      computer("orion"),
    ]);
    expect(resolved.targets.map((entry) => entry.key)).toEqual(["orion"]);
    expect(resolved.representative?.key).toBe("orion");
  });

  it("reads a chosen computer that dropped or went away as unreachable, never as another", () => {
    const offline = resolveSettingsScope({ kind: "computer", key: "orion", name: "orion" }, [
      computer("atlas", { front: true }),
      computer("orion", { online: false }),
    ]);
    expect(offline.targets).toEqual([]);
    expect(offline.representative).toBeNull();
    expect(offline.unreachable).toEqual({ key: "orion", name: "orion" });

    const gone = resolveSettingsScope({ kind: "computer", key: "orion", name: "orion" }, [
      computer("atlas", { front: true }),
    ]);
    expect(gone.targets).toEqual([]);
    expect(gone.unreachable?.name).toBe("orion");
  });
});

describe("a scoped write", () => {
  it("reaches every connected computer, each on top of its own value", async () => {
    const atlas = serve("atlas", { days: 7, keep: false });
    const orion = serve("orion", { days: 14, keep: true });
    await loadScoped(resource, "atlas");
    await loadScoped(resource, "orion");

    const ok = await saveScoped(resource, [computer("atlas"), computer("orion")], { keep: false });
    expect(ok).toBe(true);
    expect(atlas.sent.at(-1)).toEqual({ type: "set", next: { days: 7, keep: false } });
    expect(orion.sent.at(-1)).toEqual({ type: "set", next: { days: 14, keep: false } });
  });

  it("writes only to the one computer a narrowed scope names", async () => {
    const atlas = serve("atlas", { days: 7, keep: false });
    const orion = serve("orion", { days: 14, keep: true });
    await loadScoped(resource, "atlas");
    await loadScoped(resource, "orion");

    await saveScoped(resource, [computer("orion")], { days: 30 });
    expect(orion.sent.at(-1)).toEqual({ type: "set", next: { days: 30, keep: true } });
    expect(atlas.sent.some((body) => body.type === "set")).toBe(false);
  });

  it("keeps the change where it was stored and names the computer that refused it", async () => {
    serve("atlas", { days: 7, keep: false });
    serve("orion", { days: 14, keep: true }, true);
    await loadScoped(resource, "atlas");
    await loadScoped(resource, "orion");

    const ok = await saveScoped(resource, [computer("atlas"), computer("orion")], { days: 3 });
    expect(ok).toBe(false);
    expect(fake.toasts).toHaveLength(1);
    expect(fake.toasts[0]?.title).toContain("orion");
    expect(fake.toasts[0]?.title).not.toContain("atlas");
    expect(fake.toasts[0]?.description).toContain("permission denied");
    // atlas keeps the change; orion's shown value drops the refused write.
    expect(scopedValue(resource, "atlas")).toEqual({ days: 3, keep: false });
    expect(scopedValue(resource, "orion")).toEqual({ days: 14, keep: true });
  });

  it("shows a write at once, and only on the computer it was sent to", async () => {
    serve("atlas", { days: 7, keep: false });
    let release: () => void = () => undefined;
    const orion = {
      sent: [] as { type: string }[],
      request: (body: { type: string; next?: Settings }) => {
        orion.sent.push(body);
        if (body.type === "get") return Promise.resolve({ days: 14, keep: true });
        return new Promise((resolve) => {
          release = () => resolve(body.next);
        });
      },
    };
    fake.clients.orion = orion as never;
    await loadScoped(resource, "atlas");
    await loadScoped(resource, "orion");

    const saving = saveScoped(resource, [computer("orion")], { days: 30 });
    // While orion has not answered, its value already shows the change; atlas's does not.
    expect(scopedValue(resource, "orion")).toEqual({ days: 30, keep: true });
    expect(scopedValue(resource, "atlas")).toEqual({ days: 7, keep: false });
    // The write follows a fresh read of orion's value.
    await vi.waitFor(() => expect(orion.sent.some((body) => body.type === "set")).toBe(true));
    release();
    expect(await saving).toBe(true);
  });

  it("builds a write on what the computer stores now, not on what was read earlier", async () => {
    const atlasStored = { days: 7, keep: false };
    const atlas = serve("atlas", atlasStored);
    await loadScoped(resource, "atlas");
    // Another device changes atlas after this page read it.
    atlasStored.days = 30;
    await saveScoped(resource, [computer("atlas")], { keep: true });
    expect(atlas.sent.at(-1)).toEqual({ type: "set", next: { days: 30, keep: true } });
  });

  it("waits for a computer still being read, then writes on its own value", async () => {
    serve("atlas", { days: 7, keep: false });
    let answer: (value: Settings) => void = () => undefined;
    const orion = {
      sent: [] as { type: string; [key: string]: unknown }[],
      request: (body: { type: string; next?: Settings }) => {
        orion.sent.push(body);
        if (body.type === "get") return new Promise((resolve) => (answer = resolve));
        return Promise.resolve(body.next);
      },
    };
    fake.clients.orion = orion as never;
    await loadScoped(resource, "atlas");
    // orion has not answered its read when the change is made.
    const saving = saveScoped(resource, [computer("atlas"), computer("orion")], { keep: true });
    await vi.waitFor(() =>
      expect(orion.sent.filter((body) => body.type === "get")).toHaveLength(1),
    );
    answer({ days: 14, keep: false });
    expect(await saving).toBe(true);
    expect(orion.sent.at(-1)).toEqual({ type: "set", next: { days: 14, keep: true } });
  });

  it("names a computer it could not read at save time instead of skipping it", async () => {
    serve("atlas", { days: 7, keep: false });
    fake.clients.orion = {
      sent: [],
      request: () => Promise.reject(new Error("connection reset")),
    } as never;
    const ok = await saveScoped(resource, [computer("atlas"), computer("orion")], { keep: true });
    expect(ok).toBe(false);
    expect(fake.toasts[0]?.title).toContain("orion");
    expect(fake.toasts[0]?.title).not.toContain("atlas");
  });

  it("names a computer with no connection instead of skipping it", async () => {
    serve("atlas", { days: 7, keep: false });
    const ok = await saveScoped(resource, [computer("atlas"), computer("gone")], { keep: true });
    expect(ok).toBe(false);
    expect(fake.toasts[0]?.title).toContain("gone");
  });
});

describe("one field's read states", () => {
  type V = { on: boolean; extra?: string };
  const computer = (key: string) => ({ key, name: key, seed: key, online: true, front: false });
  const atlas = computer("atlas");
  const orion = computer("orion");
  const error = { code: "internal" as const, message: "refused", hint: null };
  const entry = (patch: Partial<import("./resource").ResourceEntry<V>>) => ({
    base: null,
    pending: [],
    loading: false,
    error: null,
    source: null,
    read: 1,
    reading: null,
    ...patch,
  });

  it("shows another answered computer when the preferred one's read failed", () => {
    const view = fieldView<V>(
      { atlas: entry({ error }), orion: entry({ base: { on: true } }) },
      [atlas, orion],
      "atlas",
    );
    expect(view.representative?.key).toBe("orion");
    expect(view.failed.map((entry) => entry.computer.key)).toEqual(["atlas"]);
    expect(view.pending).toEqual([]);
  });

  it("names a computer whose refresh failed even though an older value is cached", () => {
    const view = fieldView<V>(
      { atlas: entry({ base: { on: true }, error }), orion: entry({ base: { on: false } }) },
      [atlas, orion],
      "atlas",
    );
    expect(view.failed.map((entry) => entry.computer.key)).toEqual(["atlas"]);
    expect(view.answered.map((entry) => entry.computer.key)).toEqual(["atlas", "orion"]);
  });

  it("counts a failed computer being read again as pending, not failed", () => {
    const view = fieldView<V>({ atlas: entry({ error, loading: true }) }, [atlas], "atlas");
    expect(view.pending.map((computer) => computer.key)).toEqual(["atlas"]);
    expect(view.failed).toEqual([]);
  });

  it("excludes managed computers from edits even before the read returns", () => {
    const locked = new Set([atlas.key]);
    for (const base of [null, { on: true }]) {
      const view = fieldView<V>(
        { atlas: entry({ base, loading: !base }), orion: entry({ base: { on: false } }) },
        [atlas, orion],
        "atlas",
        undefined,
        undefined,
        undefined,
        locked,
      );
      expect(view.targets).toEqual([orion]);
      expect(view.representative).toBe(orion);
      expect(view.readOnly).toEqual(base ? [{ computer: atlas, value: base }] : []);
      expect(view.pending).toEqual(base ? [] : [atlas]);
    }
  });

  it("leaves a computer whose answer lacks the field out of the targets", () => {
    const view = fieldView<V>(
      { atlas: entry({ base: { on: true } }), orion: entry({ base: { on: true, extra: "x" } }) },
      [atlas, orion],
      "atlas",
      (value) => value.extra !== undefined,
    );
    expect(view.targets.map((computer) => computer.key)).toEqual(["orion"]);
    expect(view.absent.map((computer) => computer.key)).toEqual(["atlas"]);
    expect(view.representative?.key).toBe("orion");
  });
});
