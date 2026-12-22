import { beforeEach, describe, expect, it, vi } from "vitest";

import type {
  HarnessKind,
  ProxyHarnessOverride,
  ProxyModel,
  ProxyModelCatalog,
  ProxyProfile,
  ProxyProfileId,
} from "@/gen";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request }),
  onClientChange: () => () => undefined,
  useApp: () => undefined,
}));

import {
  getProxyState,
  loadProxyModels,
  proxyCatalogKey,
  proxyModelsFor,
  proxyOverrideFor,
  proxyPatch,
  resetProxyStoreForTests,
  setHarnessAccessKey,
  setHarnessOverride,
  supportsAccessKeys,
  testProxyProfile,
  updateProxyProfile,
} from "./proxyStore";

function model(id: string): ProxyModel {
  return {
    id,
    display_name: null,
    shape: "open_ai",
    source: "open_ai",
    alias_of: null,
    owned_by: null,
    context_length: null,
    max_output_tokens: null,
    fork_enriched: false,
  };
}

function profile(overrides: Partial<ProxyProfile> = {}): ProxyProfile {
  return {
    id: "proxy_a" as ProxyProfileId,
    name: "Home proxy",
    base_url: "https://proxy.example",
    default: true,
    has_management_key: true,
    has_api_key: true,
    access_keys: [],
    harnesses: [],
    capabilities: null,
    ...overrides,
  };
}

function row(
  harness: HarnessKind,
  enabled: boolean,
  overrides: Partial<ProxyHarnessOverride> = {},
): ProxyHarnessOverride {
  return {
    harness,
    enabled,
    access_key: null,
    verified: true,
    note: null,
    config_path: "",
    preview: [],
    ...overrides,
  };
}

function catalog(
  profileId: ProxyProfileId,
  models: ProxyModel[],
  accessKey: string | null = null,
): ProxyModelCatalog {
  return {
    profile_id: profileId,
    access_key: accessKey,
    models,
    aliases_merged: true,
    fetched_at: "2026-11-13T00:00:00.000Z",
  };
}

describe("proxy harness overrides", () => {
  beforeEach(() => resetProxyStoreForTests());

  it("finds the first profile with an enabled toggle for the harness", () => {
    resetProxyStoreForTests({
      profiles: [
        profile({
          id: "proxy_a",
          harnesses: [row("codex", false, { verified: false })],
        }),
        profile({
          id: "proxy_b",
          harnesses: [row("codex", true)],
        }),
      ],
    });
    const active = proxyOverrideFor("codex");
    expect(active?.profile.id).toBe("proxy_b");
    expect(proxyOverrideFor("claude_code")).toBeNull();
  });

  it("lists only the active profile's catalogue models", () => {
    resetProxyStoreForTests({
      profiles: [
        profile({
          id: "proxy_a",
          harnesses: [row("claude_code", true)],
        }),
      ],
      catalogs: {
        [proxyCatalogKey("proxy_a", null)]: catalog("proxy_a", [
          model("claude-opus"),
          model("claude-sonnet"),
        ]),
      },
    });
    expect(proxyModelsFor("claude_code").map((entry) => entry.id)).toEqual([
      "claude-opus",
      "claude-sonnet",
    ]);
    expect(proxyModelsFor("codex")).toEqual([]);
  });

  it("has no models before the catalogue arrives", () => {
    resetProxyStoreForTests({
      profiles: [
        profile({
          id: "proxy_a",
          harnesses: [row("codex", true)],
        }),
      ],
    });
    expect(proxyModelsFor("codex")).toEqual([]);
  });
});

describe("proxy harness override toggles", () => {
  beforeEach(() => {
    request.mockReset();
    resetProxyStoreForTests({
      profiles: [
        profile({
          id: "proxy_a",
          harnesses: [row("claude_code", false)],
        }),
      ],
    });
  });

  it("flips immediately, then adopts the daemon's projection", async () => {
    const saved = profile({
      id: "proxy_a",
      harnesses: [row("claude_code", true, { note: "Routed" })],
    });
    request.mockResolvedValue({ type: "proxy_profile", profile: saved });

    const call = setHarnessOverride("proxy_a", "claude_code", true);
    // Optimistic: the switch is already on before the round trip finishes.
    expect(getProxyState().profiles[0]?.harnesses[0]?.enabled).toBe(true);
    await call;

    expect(request).toHaveBeenCalledWith({
      type: "set_proxy_harness_override",
      profile_id: "proxy_a",
      harness: "claude_code",
      enabled: true,
    });
    // The toggle carries no model: rein never picks one for the harness.
    expect(request.mock.calls[0]?.[0]).not.toHaveProperty("default_model");
    expect(getProxyState().profiles[0]?.harnesses[0]?.note).toBe("Routed");
    expect(getProxyState().overridesSaving["proxy_a:claude_code"]).toBe(false);
    expect(getProxyState().saveError).toBeNull();
  });

  it("rolls the toggle back when the daemon rejects the write", async () => {
    request.mockRejectedValue(new Error("no credential store"));

    const call = setHarnessOverride("proxy_a", "claude_code", true);
    expect(getProxyState().profiles[0]?.harnesses[0]?.enabled).toBe(true);
    await call;

    expect(getProxyState().profiles[0]?.harnesses[0]?.enabled).toBe(false);
    expect(getProxyState().saveError?.message).toContain("no credential store");
    expect(getProxyState().overridesSaving["proxy_a:claude_code"]).toBe(false);
  });
});

describe("proxy model catalogues", () => {
  beforeEach(() => {
    request.mockReset();
    resetProxyStoreForTests({ profiles: [profile()] });
  });

  it("reads the cached catalogue, and re-reads the proxy only on refresh", async () => {
    request.mockResolvedValue({
      type: "proxy_models",
      catalog: catalog("proxy_a", [model("m1")]),
    });
    await loadProxyModels("proxy_a");
    await loadProxyModels("proxy_a", { refresh: true });
    expect(request.mock.calls.map((call) => call[0])).toEqual([
      { type: "list_proxy_models", profile_id: "proxy_a", refresh: false },
      { type: "list_proxy_models", profile_id: "proxy_a", refresh: true },
    ]);
    expect(getProxyState().catalogs.proxy_a?.models.map((entry) => entry.id)).toEqual(["m1"]);
  });

  it("reads and keeps one catalogue per access key", async () => {
    request.mockImplementation(async (body: { access_key?: string }) => ({
      type: "proxy_models",
      catalog: catalog(
        "proxy_a",
        [model(body.access_key === "k1" ? "cheap" : "main")],
        body.access_key ?? "k0",
      ),
    }));
    await loadProxyModels("proxy_a");
    await loadProxyModels("proxy_a", { accessKey: "k1" });
    expect(request.mock.calls[1]?.[0]).toEqual({
      type: "list_proxy_models",
      profile_id: "proxy_a",
      refresh: false,
      access_key: "k1",
    });
    const catalogs = getProxyState().catalogs;
    expect(catalogs[proxyCatalogKey("proxy_a", "k0")]?.models[0]?.id).toBe("main");
    expect(catalogs[proxyCatalogKey("proxy_a", "k1")]?.models[0]?.id).toBe("cheap");
  });
});

describe("proxy access keys per harness", () => {
  const keys = [
    { id: "k0", label: "main" },
    { id: "k1", label: "cheap" },
  ];

  beforeEach(() => {
    request.mockReset();
    resetProxyStoreForTests({
      profiles: [
        profile({
          id: "proxy_a",
          access_keys: keys,
          harnesses: [
            row("claude_code", true, { access_key: "k1" }),
            row("codex", true),
            row("opencode", false),
          ],
        }),
      ],
      catalogs: {
        [proxyCatalogKey("proxy_a", "k0")]: catalog("proxy_a", [model("main-model")], "k0"),
        [proxyCatalogKey("proxy_a", "k1")]: catalog("proxy_a", [model("cheap-model")], "k1"),
      },
    });
  });

  it("offers each harness the models of the key its toggle uses", () => {
    expect(proxyModelsFor("claude_code").map((entry) => entry.id)).toEqual(["cheap-model"]);
    // No choice means the profile's first key.
    expect(proxyModelsFor("codex").map((entry) => entry.id)).toEqual(["main-model"]);
  });

  it("changes only the key, keeps the toggle, and asks to apply", async () => {
    const saved = profile({
      id: "proxy_a",
      access_keys: keys,
      harnesses: [
        row("claude_code", true, { access_key: "k1" }),
        row("codex", true, { access_key: "k1" }),
      ],
    });
    request.mockResolvedValue({ type: "proxy_profile", profile: saved });
    const call = setHarnessAccessKey("proxy_a", "codex", "k1");
    expect(
      getProxyState().profiles[0]?.harnesses.find((entry) => entry.harness === "codex")?.access_key,
    ).toBe("k1");
    await call;
    expect(request).toHaveBeenCalledWith({
      type: "set_proxy_harness_override",
      profile_id: "proxy_a",
      harness: "codex",
      enabled: true,
      access_key: "k1",
    });
    expect(getProxyState().overridesDirty.proxy_a).toBe(true);
    expect(proxyModelsFor("codex").map((entry) => entry.id)).toEqual(["cheap-model"]);
  });

  it("puts the key back when the daemon refuses it", async () => {
    request.mockRejectedValue(new Error("this profile has no access key"));
    await setHarnessAccessKey("proxy_a", "codex", "k1");
    expect(
      getProxyState().profiles[0]?.harnesses.find((entry) => entry.harness === "codex")?.access_key,
    ).toBeNull();
    expect(getProxyState().saveError?.message).toContain("no access key");
  });

  it("does not send a key when only the toggle flips", async () => {
    request.mockResolvedValue({ type: "proxy_profile", profile: getProxyState().profiles[0] });
    await setHarnessOverride("proxy_a", "claude_code", false);
    expect(request.mock.calls[0]?.[0]).not.toHaveProperty("access_key");
  });
});

describe("a daemon from before access keys", () => {
  // What such a daemon sends: no `access_keys`, no `access_key` on a toggle
  // or a catalogue.
  function oldProfile(): ProxyProfile {
    const { access_keys: _keys, ...rest } = profile({
      id: "proxy_a",
      harnesses: [row("codex", true)],
    });
    return {
      ...rest,
      harnesses: rest.harnesses.map(({ access_key: _key, ...toggle }) => toggle),
    };
  }

  function oldCatalog(models: ProxyModel[]): ProxyModelCatalog {
    const { access_key: _key, ...rest } = catalog("proxy_a", models);
    return rest;
  }

  beforeEach(() => {
    request.mockReset();
    resetProxyStoreForTests({ profiles: [oldProfile()] });
  });

  it("reads a profile and catalogue without the new fields", async () => {
    expect(supportsAccessKeys(oldProfile())).toBe(false);
    request.mockResolvedValue({ type: "proxy_models", catalog: oldCatalog([model("old-model")]) });
    await loadProxyModels("proxy_a");
    expect(proxyModelsFor("codex").map((entry) => entry.id)).toEqual(["old-model"]);
    expect(proxyOverrideFor("codex")?.profile.id).toBe("proxy_a");
  });

  it("tests the profile and reads its one catalogue", async () => {
    request.mockImplementation(async (body: { type: string }) =>
      body.type === "test_proxy_profile"
        ? { type: "proxy_tested", report: { capabilities: null, latency_ms: 1n, diagnostics: [] } }
        : { type: "proxy_models", catalog: oldCatalog([model("old-model")]) },
    );
    await testProxyProfile("proxy_a");
    expect(request.mock.calls.map((call) => call[0])).toContainEqual({
      type: "list_proxy_models",
      profile_id: "proxy_a",
      refresh: true,
    });
  });
});

describe("probing after an edit", () => {
  const report = (latency: bigint) => ({
    capabilities: null,
    latency_ms: latency,
    diagnostics: [],
  });
  const probes = () =>
    request.mock.calls.filter(([body]) => body.type === "test_proxy_profile").length;

  beforeEach(() => {
    request.mockReset();
    resetProxyStoreForTests({
      profiles: [profile()],
      reports: { proxy_a: report(1n) as never },
    });
  });

  it("drops the old report and probes when the address or a key changes", async () => {
    let answer: (value: unknown) => void = () => undefined;
    request.mockImplementation((body: { type: string }) =>
      body.type === "update_proxy_profile"
        ? Promise.resolve({ type: "proxy_profile", profile: profile() })
        : new Promise((resolve) => {
            answer = resolve;
          }),
    );
    await updateProxyProfile("proxy_a", proxyPatch({ base_url: "https://moved.example" }));
    expect(getProxyState().reports.proxy_a).toBeUndefined();
    expect(getProxyState().testing.proxy_a).toBe(true);
    expect(probes()).toBe(1);
    answer({ type: "proxy_tested", report: report(2n) });
    await vi.waitFor(() => expect(getProxyState().testing.proxy_a).toBe(false));
    expect(getProxyState().reports.proxy_a?.latency_ms).toBe(2n);
  });

  it("leaves the report alone when only the name changes", async () => {
    request.mockResolvedValue({ type: "proxy_profile", profile: profile({ name: "Office" }) });
    await updateProxyProfile("proxy_a", proxyPatch({ name: "Office" }));
    expect(getProxyState().reports.proxy_a?.latency_ms).toBe(1n);
    expect(probes()).toBe(0);
  });

  it("keeps the newest probe's answer when an older one arrives after it", async () => {
    const answers: ((value: unknown) => void)[] = [];
    request.mockImplementation((body: { type: string }) =>
      body.type === "test_proxy_profile"
        ? new Promise((resolve) => answers.push(resolve))
        : new Promise(() => undefined),
    );
    const first = testProxyProfile("proxy_a");
    const second = testProxyProfile("proxy_a");
    answers[1]?.({ type: "proxy_tested", report: report(20n) });
    await second;
    answers[0]?.({ type: "proxy_tested", report: report(10n) });
    await first;
    expect(getProxyState().reports.proxy_a?.latency_ms).toBe(20n);
    expect(getProxyState().testing.proxy_a).toBe(false);
  });
});
