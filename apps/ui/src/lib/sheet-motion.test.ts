// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { sheetSurfaceRef } from "./sheet-motion";

function stubMotion(reduce: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("prefers-reduced-motion: reduce") ? reduce : false,
    media: query,
  }));
}

function sheetWithSlide() {
  const el = document.createElement("div");
  el.setAttribute("data-driver", "scroll-snap");
  el.setAttribute("data-open", "");
  const slide = { finish: vi.fn() };
  const ownTransition = { finish: vi.fn(), transitionProperty: "opacity" };
  el.getAnimations = () => [slide, ownTransition] as unknown as Animation[];
  return { el, slide, ownTransition };
}

function snapMarker(top: number) {
  const marker = document.createElement("div");
  marker.style.cssText = `position:absolute;top:${top}px;scroll-snap-align:start`;
  return marker;
}

async function frames(count: number) {
  for (let i = 0; i < count; i++) await new Promise((resolve) => requestAnimationFrame(resolve));
}

describe("sheetSurfaceRef", () => {
  beforeEach(() => vi.unstubAllGlobals());
  afterEach(() => vi.unstubAllGlobals());

  it("finishes the SDK's open slide when reduced motion is on", async () => {
    stubMotion(true);
    const { el, slide, ownTransition } = sheetWithSlide();
    const cleanup = sheetSurfaceRef(el);
    await frames(4);
    expect(slide.finish).toHaveBeenCalled();
    expect(ownTransition.finish).not.toHaveBeenCalled();
    cleanup?.();
  });

  it("finishes the close slide as soon as the sheet starts closing", async () => {
    stubMotion(true);
    const { el, slide } = sheetWithSlide();
    const cleanup = sheetSurfaceRef(el);
    await frames(4);
    slide.finish.mockClear();
    el.setAttribute("data-ending-style", "");
    await Promise.resolve();
    expect(slide.finish).toHaveBeenCalled();
    cleanup?.();
  });

  it("finishes the slide again when a kept-mounted sheet reopens", async () => {
    stubMotion(true);
    const { el, slide } = sheetWithSlide();
    const cleanup = sheetSurfaceRef(el);
    await frames(4);
    el.removeAttribute("data-open");
    el.setAttribute("data-closed", "");
    await frames(2);
    slide.finish.mockClear();
    el.removeAttribute("data-closed");
    el.setAttribute("data-open", "");
    await frames(5);
    expect(slide.finish).toHaveBeenCalled();
    cleanup?.();
  });

  it("puts a sheet left at its closed snap position at its open snap point", async () => {
    stubMotion(true);
    const host = document.createElement("div");
    const { el } = sheetWithSlide();
    host.append(el, snapMarker(0), snapMarker(357), snapMarker(900));
    host.scrollTop = 0;
    const cleanup = sheetSurfaceRef(el);
    await frames(6);
    expect(host.scrollTop).toBe(357);
    cleanup?.();
  });

  it("does not move a sheet that opened on screen", async () => {
    stubMotion(true);
    const host = document.createElement("div");
    const { el } = sheetWithSlide();
    host.append(el, snapMarker(357));
    host.scrollTop = 200;
    const cleanup = sheetSurfaceRef(el);
    await frames(6);
    expect(host.scrollTop).toBe(200);
    cleanup?.();
  });

  it("leaves the slide alone with normal motion", async () => {
    stubMotion(false);
    const { el, slide } = sheetWithSlide();
    const cleanup = sheetSurfaceRef(el);
    await frames(4);
    expect(slide.finish).not.toHaveBeenCalled();
    cleanup?.();
  });

  it("leaves popover presentations alone", async () => {
    stubMotion(true);
    const { el, slide } = sheetWithSlide();
    el.removeAttribute("data-driver");
    const cleanup = sheetSurfaceRef(el);
    await frames(4);
    expect(slide.finish).not.toHaveBeenCalled();
    cleanup?.();
  });
});

/** A sheet surface inside its SDK viewport, as UI SDK mounts it. */
function sheetInViewport(slot: string, inline = "auto") {
  const host = document.createElement("div");
  host.setAttribute("data-slot", slot);
  host.style.pointerEvents = inline;
  const el = document.createElement("div");
  el.setAttribute("data-driver", "scroll-snap");
  el.setAttribute("data-open", "");
  el.getAnimations = () => [];
  host.append(el);
  document.body.append(host);
  return { host, el };
}

const mutations = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("a closing sheet's viewport", () => {
  beforeEach(() => stubMotion(false));
  afterEach(() => {
    document.body.innerHTML = "";
    vi.unstubAllGlobals();
  });

  for (const slot of ["dialog-viewport", "drawer-viewport", "menu-viewport", "select-viewport"]) {
    it(`lets taps through a ${slot} as soon as its sheet starts closing`, async () => {
      const { host, el } = sheetInViewport(slot);
      const cleanup = sheetSurfaceRef(el);
      el.removeAttribute("data-open");
      el.setAttribute("data-ending-style", "");
      await mutations();
      expect(host.style.getPropertyValue("pointer-events")).toBe("none");
      expect(host.style.getPropertyPriority("pointer-events")).toBe("important");
      cleanup?.();
    });
  }

  it("gives a reopened sheet the viewport the SDK had set", async () => {
    const { host, el } = sheetInViewport("select-viewport", "auto");
    const cleanup = sheetSurfaceRef(el);
    el.removeAttribute("data-open");
    el.setAttribute("data-closed", "");
    await mutations();
    expect(host.style.pointerEvents).toBe("none");
    el.removeAttribute("data-closed");
    el.setAttribute("data-open", "");
    await mutations();
    expect(host.style.getPropertyValue("pointer-events")).toBe("auto");
    expect(host.style.getPropertyPriority("pointer-events")).toBe("");
    cleanup?.();
  });

  it("leaves a popover's parent alone", async () => {
    const { host, el } = sheetInViewport("menu-viewport");
    el.removeAttribute("data-driver");
    const cleanup = sheetSurfaceRef(el);
    el.removeAttribute("data-open");
    el.setAttribute("data-ending-style", "");
    await mutations();
    expect(host.style.pointerEvents).toBe("auto");
    cleanup?.();
  });

  it("never touches a parent that is not a viewport", async () => {
    const { host, el } = sheetInViewport("menu-positioner");
    const cleanup = sheetSurfaceRef(el);
    el.removeAttribute("data-open");
    el.setAttribute("data-ending-style", "");
    await mutations();
    expect(host.style.pointerEvents).toBe("auto");
    cleanup?.();
  });
});
