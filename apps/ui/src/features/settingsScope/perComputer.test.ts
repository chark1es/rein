import { beforeEach, describe, expect, it, vi } from "vitest";

/** Two computers, each with its own client; `focus` is the one in front. */
const app = vi.hoisted(() => {
  const clients: Record<
    string,
    { name: string; proxyFails: boolean; request: ReturnType<typeof vi.fn> }
  > = {};
  return { focus: "atlas", clients, changes: new Set<() => void>() };
});

vi.mock("@/lib/store/appStore", () => ({
  getState: () => ({ focus: app.focus }),
  getClient: () => app.clients[app.focus],
  clientFor: (key: string) => app.clients[key] ?? null,
  onClientChange: (listener: () => void) => {
    app.changes.add(listener);
    return () => app.changes.delete(listener);
  },
  useApp: () => undefined,
}));

const { computerClient, resetPerComputerStoresForTests } = await import("./perComputer");
const { frontHarnessStore, harnessStoreOf, loadHarnessVersions } = await import(
  "@/features/harnesses/harnessStore"
);
const { addTextGenerator, frontTextGenerationStore, textGenerationStoreOf } = await import(
  "@/features/text-generation/textGenerationStore"
);
const { frontProxyStore, proxyStoreOf } = await import("@/features/proxy/proxyStore");

/** One CLIProxyAPI profile, named for its computer. */
function profile(name: string) {
  return {
    id: `p_${name}`,
    name: `${name} proxy`,
    base_url: "https://proxy.example",
    default: true,
    has_management_key: false,
    has_api_key: true,
    access_keys: [],
    harnesses: [],
    capabilities: null,
  };
}

function client(name: string, harness: string) {
  return {
    name,
    /** Set to make this computer's proxy profiles unreadable. */
    proxyFails: false,
    request: vi.fn(async (body: { type: string; generator?: { name: string; model: string } }) => {
      if (body.type === "list_proxy_profiles") {
        if (app.clients[name]?.proxyFails) throw new Error("proxy unreadable");
        return { type: "proxy_profiles", profiles: [profile(name)] };
      }
      if (body.type === "set_proxy_harness_override") {
        return {
          type: "proxy_profile",
          profile: {
            ...profile(name),
            harnesses: [
              {
                harness: "codex",
                enabled: true,
                access_key: null,
                verified: false,
                note: null,
                config_path: "",
                preview: [],
              },
            ],
          },
        };
      }
      if (body.type === "list_proxy_models" || body.type === "list_proxy_limits") {
        throw new Error("not in this test");
      }
      if (body.type === "list_harness_versions") {
        return {
          type: "harness_versions",
          harnesses: [
            {
              harness,
              installed: "1.0.0",
              latest: null,
              update_available: false,
              method: null,
              path: null,
            },
          ],
        };
      }
      if (body.type === "add_text_generator") {
        return {
          type: "text_generator",
          generator: {
            id: `tg_${name}`,
            name: body.generator?.name,
            kind: "open_ai_compatible",
            base_url: "https://example.invalid/v1",
            model: body.generator?.model,
            has_api_key: false,
          },
        };
      }
      throw new Error(body.type);
    }),
  };
}

/** Another computer comes to the front, as the app does it. */
function bringToFront(key: string) {
  app.focus = key;
  for (const listener of [...app.changes]) listener();
}

beforeEach(() => {
  app.focus = "atlas";
  app.clients.atlas = client("atlas", "claude_code");
  app.clients.orion = client("orion", "codex");
  resetPerComputerStoresForTests();
});

describe("one store per computer, kept across changes of the computer in front", () => {
  it("reads through the app's own client only for the computer in front", () => {
    expect(computerClient("atlas")).toBe(app.clients.atlas);
    expect(computerClient("orion")).toBe(app.clients.orion);
    bringToFront("orion");
    expect(computerClient("orion")).toBe(app.clients.orion);
  });

  it("keeps a harness list read while its computer was in front in that computer's store", async () => {
    await loadHarnessVersions();
    // The front's store is atlas's own store: the same object, not a copy.
    expect(frontHarnessStore.getHarnessState()).toBe(harnessStoreOf("atlas").getHarnessState());
    bringToFront("orion");
    // atlas's list stays atlas's; the front is orion's own store now.
    expect(
      harnessStoreOf("atlas")
        .getHarnessState()
        .rows.map((row) => row.harness),
    ).toEqual(["claude_code"]);
    expect(frontHarnessStore.getHarnessState()).toBe(harnessStoreOf("orion").getHarnessState());
    expect(frontHarnessStore.getHarnessState().rows).toEqual([]);
  });

  it("puts a generator added through the app's own screens into that computer's store", async () => {
    bringToFront("orion");
    await addTextGenerator({
      name: "Orion new",
      kind: "open_ai_compatible",
      base_url: "https://example.com/v1",
      model: "o-new",
      api_key: null,
    } as never);
    bringToFront("atlas");
    // Every view of orion agrees, whichever computer is in front now.
    expect(
      textGenerationStoreOf("orion")
        .getTextGenerationState()
        .generators.map((g) => g.id),
    ).toEqual(["tg_orion"]);
    expect(frontTextGenerationStore.getTextGenerationState().generators).toEqual([]);
    expect(app.clients.atlas?.request).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: "add_text_generator" }),
    );
  });

  it("gives a computer whose client is replaced a new, empty generator store, and the old one sends nothing", async () => {
    bringToFront("orion");
    await addTextGenerator({
      name: "Orion new",
      kind: "open_ai_compatible",
      base_url: "https://example.com/v1",
      model: "o-new",
      api_key: null,
    } as never);
    const old = textGenerationStoreOf("orion");
    const before = app.clients.orion;
    // orion is switched off and on: a new connection, a new client.
    app.clients.orion = client("orion", "codex");
    const fresh = textGenerationStoreOf("orion");
    expect(fresh).not.toBe(old);
    expect(fresh.getTextGenerationState().generators).toEqual([]);
    expect(fresh.getTextGenerationState().loaded).toBe(false);
    // The old store's actions never reach the stopped client.
    const sent = before?.request.mock.calls.length ?? 0;
    await old.loadTextGenerators();
    expect(before?.request.mock.calls.length).toBe(sent);
    // The new store asks the new client.
    await fresh.loadTextGenerators().catch(() => undefined);
    expect(app.clients.orion?.request).toHaveBeenCalledWith({ type: "list_text_generators" });
  });

  it("keeps a proxy change not yet applied on orion when orion comes to the front", async () => {
    const orion = proxyStoreOf("orion");
    await orion.loadProxyProfiles();
    await orion.setHarnessOverride("p_orion", "codex", true);
    expect(orion.getProxyState().overridesDirty.p_orion).toBe(true);
    bringToFront("orion");
    // The app's own screens now read orion's one store: the change is still to apply.
    expect(frontProxyStore.getProxyState().overridesDirty.p_orion).toBe(true);
    expect(frontProxyStore.getProxyState().profiles.map((entry) => entry.id)).toEqual(["p_orion"]);
  });

  it("never shows atlas's proxy profile for orion when orion's read fails", async () => {
    await frontProxyStore.loadProxyProfiles();
    expect(frontProxyStore.getProxyState().profiles.map((entry) => entry.id)).toEqual(["p_atlas"]);
    if (app.clients.orion) app.clients.orion.proxyFails = true;
    bringToFront("orion");
    await frontProxyStore.loadProxyProfiles();
    expect(frontProxyStore.getProxyState().profiles).toEqual([]);
    expect(frontProxyStore.getProxyState().error).not.toBeNull();
    expect(
      proxyStoreOf("atlas")
        .getProxyState()
        .profiles.map((entry) => entry.id),
    ).toEqual(["p_atlas"]);
  });
});
