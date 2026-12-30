// @vitest-environment jsdom

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const SOURCE = readFileSync(resolve(__dirname, "../../../public/theme-boot.js"), "utf8");

/** What a tab remembers across reloads. */
let session: Map<string, string>;
const reload = vi.fn();

/** Loads the page: the boot script runs, then the app's script fails if told so. */
function load(options: { languages?: string[]; refuses?: boolean; tauri?: boolean } = {}) {
  document.body.innerHTML = '<div id="root"><div class="q-boot"></div></div>';
  let onError = (_event: { target: unknown }) => {};
  const storage = {
    getItem: (key: string) => {
      if (options.refuses) throw new Error("storage refused");
      return session.get(key) ?? null;
    },
    setItem: (key: string, value: string) => void session.set(key, value),
  };
  const page = {
    addEventListener: (type: string, listener: typeof onError, capture: boolean) => {
      if (type === "error" && capture) onError = listener;
    },
    navigator: { languages: options.languages ?? ["en-GB"] },
    localStorage: { getItem: () => null },
    sessionStorage: storage,
    location: { search: "", pathname: "/app/", reload },
    ...(options.tauri ? { __TAURI_INTERNALS__: {} } : {}),
  };
  Object.defineProperty(document, "currentScript", {
    configurable: true,
    value: { src: "http://localhost/app/theme-boot.js" },
  });
  new Function("window", SOURCE)(page);
  return (build: string, type = "module") => {
    const script = document.createElement("script");
    script.type = type;
    script.src = build;
    onError({ target: script });
  };
}
const main = (build: string) => `http://localhost/app/assets/index-${build}.js`;
const alert = () => document.querySelector('#root [role="alert"]');

beforeEach(() => {
  session = new Map();
  reload.mockClear();
});
afterEach(() => {
  document.body.innerHTML = "";
});

describe("a start whose code does not arrive", () => {
  it("loads the page again once for a build, then says so with a Retry", () => {
    load()(main("a"));
    expect(reload).toHaveBeenCalledTimes(1);
    expect(alert()).toBeNull();

    load()(main("a"));
    expect(reload).toHaveBeenCalledTimes(1);
    expect(alert()?.textContent).toContain("rein could not load");
    document.querySelector<HTMLButtonElement>("#root button")?.click();
    expect(reload).toHaveBeenCalledTimes(2);

    // Another build is another try.
    load()(main("b"));
    expect(reload).toHaveBeenCalledTimes(3);
  });

  it("never reloads where it cannot remember having done so", () => {
    load({ refuses: true, languages: ["ja-JP"] })(main("a"));
    expect(reload).not.toHaveBeenCalled();
    expect(alert()?.textContent).toContain("再試行");
  });

  it("leaves other files, a dev server and the apps on a device alone", () => {
    load()(main("a"), "text/javascript");
    load()("http://localhost/src/main.tsx");
    load({ tauri: true })(main("a"));
    expect(reload).not.toHaveBeenCalled();
    expect(alert()).toBeNull();
  });
});
