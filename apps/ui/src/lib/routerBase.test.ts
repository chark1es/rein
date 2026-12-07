import { afterEach, describe, expect, it, vi } from "vitest";

/** The router reads Vite's `BASE_URL` once, when it loads. */
async function routerAt(base: string) {
  vi.stubEnv("BASE_URL", base);
  vi.resetModules();
  return import("./router");
}

afterEach(() => {
  vi.unstubAllEnvs();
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
});
