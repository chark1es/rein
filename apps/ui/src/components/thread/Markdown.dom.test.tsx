// @vitest-environment jsdom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

import { closePreview, getState, navigate } from "@/lib/store/appStore";
import { ForgeMarkdown } from "./ForgeMarkdown";
import { Markdown } from "./Markdown";

await ensureNamespaces(["ide", "thread"]);

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let roots: Root[] = [];

function render(text: string, interceptHtmlLinks: boolean): HTMLElement {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => root.render(<Markdown text={text} interceptHtmlLinks={interceptHtmlLinks} />));
  roots.push(root);
  return container;
}

function click(container: HTMLElement, init: MouseEventInit = {}): MouseEvent {
  const anchor = container.querySelector("a");
  if (!anchor) throw new Error("no link");
  const event = new MouseEvent("click", { bubbles: true, cancelable: true, ...init });
  act(() => {
    anchor.dispatchEvent(event);
  });
  return event;
}

beforeEach(() => {
  closePreview();
  navigate({ kind: "thread", threadId: "thread_1" });
});

afterEach(() => {
  act(() => {
    for (const root of roots) root.unmount();
  });
  roots = [];
  document.body.innerHTML = "";
  closePreview();
});

describe("markdown HTML links", () => {
  it("opens a relative HTML link in the preview from a thread message", () => {
    const container = render("[report](reports/report.html)", true);
    const event = click(container);
    expect(event.defaultPrevented).toBe(true);
    expect(getState().ui.preview).toEqual({
      threadId: "thread_1",
      path: "reports/report.html",
    });
  });

  it("leaves the link alone outside thread messages", () => {
    const container = render("[report](reports/report.html)", false);
    const event = click(container);
    expect(event.defaultPrevented).toBe(false);
    expect(getState().ui.preview).toBeNull();
  });

  it("never intercepts a modifier-click", () => {
    const container = render("[report](reports/report.html)", true);
    const event = click(container, { metaKey: true });
    expect(event.defaultPrevented).toBe(false);
    expect(getState().ui.preview).toBeNull();
  });

  it("leaves web links to the browser", () => {
    const container = render("[docs](https://example.com/docs)", true);
    const event = click(container);
    expect(event.defaultPrevented).toBe(false);
    expect(getState().ui.preview).toBeNull();
  });

  it("turns a local path into a file reference instead of a browser link (ADR-128)", () => {
    const container = render("[png](reports/chart.png)", true);
    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector(".md-file-ref")?.textContent).toBe("png");
  });
});

function renderForge(text: string): HTMLElement {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => root.render(<ForgeMarkdown text={text} />));
  roots.push(root);
  return container;
}

describe("forge HTML", () => {
  // The shape Dependabot writes into every PR body.
  const dependabot = [
    "Bumps cookie.",
    "<details> <summary>Changelog</summary> <p><em>Sourced from",
    '<a href="https://github.com/rwf2/cookie-rs/blob/master/CHANGELOG.md">changelog</a>.</em></p>',
    "<blockquote> <h2>Version 0.18.3</h2> <ul> <li>Private cookies use OS nonces.</li> </ul>",
    "</blockquote> </details> <br />",
    "",
    "[![Dependabot compatibility score](https://example.test/badge.svg)](https://docs.example.test/score)",
  ].join("\n");

  it("renders details, headings, lists and links instead of their tags", () => {
    const container = renderForge(dependabot);
    expect(container.textContent).not.toContain("<details>");
    expect(container.querySelector("details > summary")?.textContent).toBe("Changelog");
    expect(container.querySelector("blockquote h2")?.textContent).toBe("Version 0.18.3");
    expect(container.querySelector("li")?.textContent).toBe("Private cookies use OS nonces.");
    const link = container.querySelector('a[href^="https://github.com/rwf2"]');
    expect(link?.getAttribute("target")).toBe("_blank");
  });

  it("shows a remote image as its alt text inside its link, without fetching it", () => {
    const container = renderForge(dependabot);
    expect(container.querySelector("img")).toBeNull();
    const alt = container.querySelector('a[href="https://docs.example.test/score"] .md-img-alt');
    expect(alt?.textContent).toBe("Dependabot compatibility score");
  });

  it("links a bare remote image to its source", () => {
    const container = renderForge('<img src="https://example.test/shot.png" alt="Screenshot">');
    const link = container.querySelector('a[href="https://example.test/shot.png"]');
    expect(link?.textContent).toBe("Screenshot");
  });

  it("drops script, handlers and styles", () => {
    const container = renderForge(
      '<script>window.bad = 1</script><p onclick="bad()" style="color:red">hi</p><a href="javascript:bad()">x</a>',
    );
    expect(container.querySelector("script")).toBeNull();
    const paragraph = container.querySelector("p");
    expect(paragraph?.getAttribute("onclick")).toBeNull();
    expect(paragraph?.getAttribute("style")).toBeNull();
    expect(container.querySelector("a")?.getAttribute("href") ?? "").not.toContain("javascript");
  });

  it("keeps raw HTML as text in agent messages", () => {
    const container = render("<details><summary>x</summary></details>", false);
    expect(container.querySelector("details")).toBeNull();
  });
});

describe("a table", () => {
  const TABLE = "| Name | Value |\n| --- | --- |\n| a | 1 |";

  it("scrolls in a named region the keyboard reaches, in a reply and in a forge body", () => {
    const reply = render(TABLE, true);
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    act(() => root.render(<ForgeMarkdown text={TABLE} />));
    roots.push(root);
    for (const place of [reply, container]) {
      const region = place.querySelector<HTMLElement>(".stream-prose > .md-table");
      expect(region?.tabIndex).toBe(0);
      expect(region?.getAttribute("aria-label")).toBe("Table");
      expect(region?.querySelectorAll("table td")).toHaveLength(2);
    }
  });
});
