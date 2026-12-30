// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { fold } from "./palette";
import { rangesIn } from "./threadFind";

function found(html: string, query: string): string[] {
  const root = document.createElement("div");
  root.innerHTML = html;
  return rangesIn(root, fold(query)).map((range) => range.toString());
}

describe("rangesIn", () => {
  it("marks a match that crosses a highlighter's spans", () => {
    const code =
      '<pre><code><span class="line"><span>const</span><span> foo</span><span>(</span><span>bar</span></span></code></pre>';
    expect(found(code, "const foo")).toEqual(["const foo"]);
    expect(found(code, "foo(bar")).toEqual(["foo(bar"]);
    expect(found("<p>a <strong>bold</strong> move</p>", "a bold move")).toEqual(["a bold move"]);
  });

  it("leaves out a control's own words", () => {
    const block =
      '<div><button data-find-skip=""><span>Copy</span></button><pre><code>copy me</code></pre></div>';
    expect(found(block, "copy")).toEqual(["copy"]);
  });

  it("ends a match in the node of its last character", () => {
    const root = document.createElement("p");
    root.innerHTML = "<span>one</span><span>two</span>";
    const [range] = rangesIn(root, "one");
    expect(range?.startContainer.nodeValue).toBe("one");
    expect(range?.endContainer.nodeValue).toBe("one");
    const [second] = rangesIn(root, "two");
    expect(second?.startContainer.nodeValue).toBe("two");
    expect(second?.startOffset).toBe(0);
  });

  it("never joins two blocks, two lines or a row's separate labels", () => {
    expect(found("<p>one</p><p>two</p>", "onetwo")).toEqual([]);
    expect(found("<p>one<br>two</p>", "onetwo")).toEqual([]);
    expect(found("<ul><li>one<ul><li>two</li></ul></li></ul>", "onetwo")).toEqual([]);
    expect(found("<div><span>Bash</span><span>ls</span></div>", "hl")).toEqual([]);
  });

  it("maps matches past decomposed accents to the right characters", () => {
    const text = "Cafe\u0301 olé, resume\u0301 done";
    expect(found(`<p>${text}</p>`, "resume")).toEqual(["resume\u0301"]);
    expect(found(`<p>${text}</p>`, "done")).toEqual(["done"]);
    expect(found("<p>e\u0301 <em>한글</em> x</p>".normalize("NFD"), "한글")).toEqual([
      "한글".normalize("NFD"),
    ]);
  });

  it("stays fast in a block of thousands of spans", () => {
    const html = `<pre><code>${"<span>let</span><span> x</span>".repeat(2_500)}</code></pre>`;
    const root = document.createElement("div");
    root.innerHTML = html;
    const start = performance.now();
    expect(rangesIn(root, "let x")).toHaveLength(2_500);
    expect(performance.now() - start).toBeLessThan(1_000);
  });
});
