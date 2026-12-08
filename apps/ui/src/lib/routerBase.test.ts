import { afterEach, describe, expect, it, vi } from "vitest";

/** The router reads Vite's `BASE_URL` once, when it loads. */
async function routerAt(base: string) {
  vi.stubEnv("BASE_URL", base);
  vi.resetModules();
  return import("./router");
}

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("sign-in callback at the root base (apps, vite dev)", () => {
  it("is /auth/callback and returns anywhere on the page's own paths", async () => {
    const router = await routerAt("/");
    expect(router.withBase(router.AUTH_CALLBACK_ROUTE)).toBe("/auth/callback");
    expect(router.isAuthCallbackPath("/auth/callback")).toBe(true);
    expect(router.isAuthCallbackPath("/auth/callback/")).toBe(true);
    expect(router.safeReturnTo("/t/thr_1?x=1")).toBe("/t/thr_1?x=1");
    expect(router.safeReturnTo("/auth/callback?code=1")).toBe("/");
  });
});

describe("sign-in callback under /app/", () => {
  it("lives under the base", async () => {
    const router = await routerAt("/app/");
    expect(router.withBase(router.AUTH_CALLBACK_ROUTE)).toBe("/app/auth/callback");
    expect(router.isAuthCallbackPath("/app/auth/callback")).toBe(true);
    // The site's own path and the demo's are not this build's callback.
    expect(router.isAuthCallbackPath("/auth/callback")).toBe(false);
    expect(router.isAuthCallbackPath("/demo/auth/callback")).toBe(false);
  });

  it("returns only inside the base", async () => {
    const router = await routerAt("/app/");
    expect(router.safeReturnTo("/app/t/thr_1?connect=x")).toBe("/app/t/thr_1?connect=x");
    expect(router.safeReturnTo("/app/settings/hosts")).toBe("/app/settings/hosts");
    expect(router.safeReturnTo("/app")).toBe("/app");
    for (const outside of [
      null,
      "",
      "/",
      "/demo/",
      "/application",
      "/v1/machines",
      "//evil.example/app/",
      "/\\evil.example",
      "https://evil.example/app/",
      "/app/auth/callback?code=1",
    ]) {
      expect(router.safeReturnTo(outside)).toBe("/app/");
    }
  });

  it("judges a path by where its dot segments lead, on the page's own origin", async () => {
    vi.stubGlobal("window", { location: { origin: "https://relay.example" } });
    const router = await routerAt("/app/");
    for (const outside of [
      "/app/../demo/",
      "/app/./../demo/t/x",
      "/app/%2e%2e/demo/",
      "/app/%2E%2E/demo/",
      "/app/.%2e/demo/",
      "/app/t/../../v1/machines",
      "/app\\..\\demo/",
      "/app/../app/auth/callback",
      "/app/./auth/callback",
      "/app/%2e/auth/callback/",
      "https://evil.example/app/",
      "https://relay.example.evil.example/app/",
      "http://relay.example/app/",
      "javascript:alert(1)",
    ]) {
      expect(router.safeReturnTo(outside), outside).toBe("/app/");
    }
    expect(router.safeReturnTo("/app/./t/thr_1")).toBe("/app/t/thr_1");
    expect(router.safeReturnTo("/app/settings/../t/thr_1?x=1#y")).toBe("/app/t/thr_1?x=1#y");
    expect(router.safeReturnTo("/app/%2e/settings/hosts")).toBe("/app/settings/hosts");
    expect(router.safeReturnTo("https://relay.example/app/t/thr_1")).toBe("/app/t/thr_1");
  });

  it("at the root base, keeps the origin and refuses the callback however it is spelled", async () => {
    vi.stubGlobal("window", { location: { origin: "http://localhost:1420" } });
    const router = await routerAt("/");
    expect(router.safeReturnTo("/t/../settings/hosts")).toBe("/settings/hosts");
    expect(router.safeReturnTo("/x/../auth/callback")).toBe("/");
    expect(router.safeReturnTo("/%2e/auth/callback")).toBe("/");
    expect(router.safeReturnTo("//evil.example/")).toBe("/");
  });
});

describe("a thread's address (Copy link)", () => {
  it("is under the base in the hosted app", async () => {
    vi.stubGlobal("window", { location: { origin: "https://relay.example" } });
    const router = await routerAt("/app/");
    expect(router.threadUrl("thr_1")).toBe("https://relay.example/app/t/thr_1");
    expect(router.threadUrl("thr a/b")).toBe("https://relay.example/app/t/thr%20a%2Fb");
  });

  it("is at the root in a build served there", async () => {
    vi.stubGlobal("window", { location: { origin: "http://localhost:1420" } });
    const router = await routerAt("/");
    expect(router.threadUrl("thr_1")).toBe("http://localhost:1420/t/thr_1");
  });

  it("reads back as the same thread", async () => {
    vi.stubGlobal("window", { location: { origin: "https://relay.example" } });
    const router = await routerAt("/app/");
    const url = new URL(router.threadUrl("thr a/b"));
    expect(router.parseRoute(router.stripBase(url.pathname))).toEqual({
      kind: "thread",
      threadId: "thr a/b",
    });
  });
});

describe("settings routes", () => {
  it("keeps bare /settings as the list of sections and a section as itself", async () => {
    const router = await routerAt("/");
    expect(router.parseRoute("/settings")).toEqual(router.SETTINGS_ROUTE);
    expect(router.parseRoute("/settings/")).toEqual(router.SETTINGS_ROUTE);
    expect(router.parseRoute("/settings/hosts")).toEqual({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/hosts",
    });
    expect(router.parseRoute("/settings/general/extra")).toEqual({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/general",
    });
  });
});
