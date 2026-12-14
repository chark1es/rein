import { describe, expect, it } from "vitest";
import { isLocalLink } from "@/lib/browserLinks";
import { loadUrl, loopbackPort, normaliseAddress, shownUrl } from "./address";
import { parseEvalResult, refusalCode } from "./bridge";
import { cropRect, type PickedElement, readPicked } from "./pick";
import {
  activeTab,
  addTab,
  EMPTY,
  MAX_TABS,
  newTabId,
  patchTab,
  removeTab,
  type TabsState,
  tabsOf,
} from "./tabs";
import { placePage } from "./viewport";

describe("address bar", () => {
  it("turns hosts and ports into addresses", () => {
    expect(normaliseAddress("localhost:5173")).toEqual({ ok: true, url: "http://localhost:5173/" });
    expect(normaliseAddress("5173")).toEqual({ ok: true, url: "http://localhost:5173/" });
    expect(normaliseAddress(":8080")).toEqual({ ok: true, url: "http://localhost:8080/" });
    expect(normaliseAddress("127.0.0.1:8000/api?x=1")).toEqual({
      ok: true,
      url: "http://127.0.0.1:8000/api?x=1",
    });
    expect(normaliseAddress("example.com")).toEqual({ ok: true, url: "https://example.com/" });
    expect(normaliseAddress("app.localhost:3000")).toEqual({
      ok: true,
      url: "http://app.localhost:3000/",
    });
    expect(normaliseAddress("  https://example.com/a#b ")).toEqual({
      ok: true,
      url: "https://example.com/a#b",
    });
    expect(normaliseAddress("about:blank")).toEqual({ ok: true, url: "about:blank" });
  });

  it("refuses what is not a web page", () => {
    for (const input of [
      "file:///etc/passwd",
      "javascript:alert(1)",
      "data:text/html,hi",
      "tauri://localhost/",
      "rein-preview://x",
      "chrome://settings",
    ]) {
      expect(normaliseAddress(input), input).toEqual({ ok: false, reason: "scheme" });
    }
    expect(normaliseAddress("")).toEqual({ ok: false, reason: "empty" });
    expect(normaliseAddress("how do I center a div")).toEqual({ ok: false, reason: "notAddress" });
    expect(normaliseAddress("readme")).toEqual({ ok: false, reason: "notAddress" });
    expect(normaliseAddress("99999")).toEqual({ ok: false, reason: "notAddress" });
  });

  it("knows a thread's localhost", () => {
    expect(loopbackPort("http://localhost:5173/x")).toBe(5173);
    expect(loopbackPort("http://127.0.0.1/")).toBe(80);
    expect(loopbackPort("https://[::1]/")).toBe(443);
    expect(loopbackPort("https://example.com:5173/")).toBeNull();
    expect(loopbackPort("file:///x")).toBeNull();
  });

  it("loads a forwarded port on the forward and shows the server's own address", () => {
    const forwarded = { port: 5173, origin: "http://127.0.0.1:54001" };
    const shown = "http://localhost:5173/settings?tab=2#top";
    const loaded = loadUrl(shown, forwarded);
    expect(loaded).toBe("http://127.0.0.1:54001/settings?tab=2#top");
    expect(shownUrl(loaded, forwarded)).toBe(shown);
    // Another port, or another site, is left alone.
    expect(loadUrl("http://localhost:3000/", forwarded)).toBe("http://localhost:3000/");
    expect(shownUrl("https://example.com/", forwarded)).toBe("https://example.com/");
    expect(loadUrl(shown, null)).toBe(shown);
  });

  it("recognises local links in messages", () => {
    expect(isLocalLink("http://localhost:5173/")).toBe(true);
    expect(isLocalLink("http://127.0.0.1:8000")).toBe(true);
    expect(isLocalLink("https://[::1]:3000/a")).toBe(true);
    expect(isLocalLink("https://localhost.example.com/")).toBe(false);
    expect(isLocalLink("file:///tmp/x.html")).toBe(false);
    expect(isLocalLink(undefined)).toBe(false);
  });
});

describe("viewport presets", () => {
  const room = { x: 100, y: 50, width: 400, height: 900 };

  it("fill uses the whole page area", () => {
    expect(placePage(room, "fill")).toEqual({ ...room, zoom: 1 });
  });

  it("a preset that fits keeps its size, centred across", () => {
    const place = placePage({ ...room, width: 800 }, "phone");
    expect(place).toEqual({ x: 100 + 205, y: 50, width: 390, height: 844, zoom: 1 });
  });

  it("a preset that does not fit shrinks with page zoom, keeping its CSS width", () => {
    const place = placePage(room, "desktop");
    expect(place.zoom).toBeCloseTo(400 / 1440);
    expect(place.width / place.zoom).toBeCloseTo(1440, 0);
    expect(placePage({ ...room, width: 10, height: 10 }, "desktop").zoom).toBe(0.25);
  });
});

describe("tabs", () => {
  const add = (state: TabsState, id: string, threadId = "t1", front = true) => {
    const next = addTab(state, { id, threadId, owner: "person", url: "about:blank" }, { front });
    if (!next) throw new Error("full");
    return next;
  };

  it("opens tabs per thread, the newest in front", () => {
    let state = add(EMPTY, "a");
    state = add(state, "b");
    state = add(state, "c", "t2");
    expect(tabsOf(state, "t1").map((tab) => tab.id)).toEqual(["a", "b"]);
    expect(activeTab(state, "t1")?.id).toBe("b");
    expect(activeTab(state, "t2")?.id).toBe("c");
    // A background tab does not take the front unless the thread has none.
    state = add(state, "d", "t1", false);
    expect(activeTab(state, "t1")?.id).toBe("b");
  });

  it("brings a neighbour forward when the front tab closes", () => {
    let state = add(add(add(EMPTY, "a"), "b"), "c");
    state = removeTab({ ...state, active: { t1: "b" } }, "b");
    expect(activeTab(state, "t1")?.id).toBe("c");
    state = removeTab(state, "c");
    expect(activeTab(state, "t1")?.id).toBe("a");
    state = removeTab(state, "a");
    expect(activeTab(state, "t1")).toBeNull();
  });

  it("stops at the shell's limit and never moves a tab to another thread", () => {
    let state = EMPTY;
    for (let i = 0; i < MAX_TABS; i += 1) state = add(state, `t${i}`);
    expect(addTab(state, { id: "x", threadId: "t1", owner: "person", url: "a" })).toBeNull();
    const patched = patchTab(state, "t0", { threadId: "elsewhere", title: "Home" } as never);
    expect(patched.tabs[0]?.threadId).toBe("t1");
    expect(patched.tabs[0]?.title).toBe("Home");
  });

  it("an agent's tab starts under the agent's control", () => {
    const state = addTab(EMPTY, { id: "a", threadId: "t1", owner: "agent", url: "x" });
    expect(state?.tabs[0]?.control).toBe("agent");
  });

  it("makes ids the shell accepts", () => {
    expect(newTabId()).toMatch(/^[a-z0-9]{10}$/);
  });
});

describe("picked elements", () => {
  const raw = {
    selector: "main > button:nth-of-type(2)",
    tag: "button",
    role: "button",
    name: "Save",
    text: "Save",
    rect: { x: 100, y: 40, width: 80, height: 30 },
    viewport: { width: 800, height: 600 },
    url: "http://127.0.0.1:54001/settings",
    title: "Settings",
  };

  it("keeps only well-formed answers, at bounded size", () => {
    const picked = readPicked({ ...raw, text: "x".repeat(5000), extra: "ignored" });
    expect(picked?.text.length).toBe(500);
    expect(picked && "extra" in picked).toBe(false);
    expect(readPicked({ ...raw, rect: { x: "1" } })).toBeNull();
    expect(readPicked({ ...raw, viewport: { width: 0, height: 10 } })).toBeNull();
    expect(readPicked(null)).toBeNull();
    expect(readPicked("<script>")).toBeNull();
  });

  it("crops around the element in the screenshot's pixels", () => {
    const picked = readPicked(raw) as PickedElement;
    // A 2x screenshot of the 800 px viewport.
    expect(cropRect(picked, 1600, 1200)).toEqual({ x: 176, y: 56, width: 208, height: 108 });
    // Clamped to the image, and nothing for a box wholly outside it.
    expect(
      cropRect({ ...picked, rect: { x: 790, y: 590, width: 40, height: 40 } }, 800, 600),
    ).toEqual({ x: 778, y: 578, width: 22, height: 22 });
    expect(
      cropRect({ ...picked, rect: { x: -50, y: -50, width: 20, height: 20 } }, 800, 600),
    ).toBeNull();
  });
});

describe("the shell bridge", () => {
  it("reads the shell's refusals and script answers", () => {
    expect(refusalCode(new Error("refused:app_origin"))).toBe("app_origin");
    expect(refusalCode("refused:scheme")).toBe("scheme");
    expect(refusalCode(new Error("could not open"))).toBeNull();
    expect(parseEvalResult('{"ok":true}')).toEqual({ ok: true });
    expect(parseEvalResult("")).toBeNull();
    expect(parseEvalResult("not json")).toBeNull();
  });
});
