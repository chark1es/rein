// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { AttachmentId, BlobInfo } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import {
  closePreview,
  getState,
  navigate,
  setPanelTab,
  takePendingIdePath,
} from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";

const resolved = vi.hoisted(() => ({
  calls: [] as Array<[string, string]>,
  answers: new Map<string, unknown>(),
}));
const fetched = vi.hoisted(() => [] as Array<{ id: string; thumbnail: boolean }>);

vi.mock("@/features/attachments/messageImages", () => ({
  threadClient: () => null,
  blobAsAttachment: (blob: BlobInfo) => ({
    id: blob.id,
    name: blob.name,
    mime: blob.mime,
    size: blob.size,
    local_path: "",
  }),
  resolveMessageImage: (threadId: string, path: string) => {
    resolved.calls.push([threadId, path]);
    const answer = resolved.answers.get(path);
    return answer
      ? Promise.resolve(answer)
      : Promise.resolve({ state: "unavailable", reason: "missing", name: "x" });
  },
}));

vi.mock("@/features/attachments/use-blob", () => ({
  useBlobUrl: (id: string, options: { thumbnail?: boolean; enabled?: boolean } = {}) => {
    fetched.push({ id, thumbnail: options.thumbnail ?? false });
    return options.enabled === false
      ? { url: null, loading: true, error: null }
      : { url: `blob:${id}`, loading: false, error: null };
  },
}));

import { Markdown } from "./Markdown";
import { MessageThreadContext } from "./MessageMedia";

await ensureNamespaces(["ide", "thread"]);

beforeAll(installPopupStubs);

function blob(id: string, name: string): BlobInfo {
  return {
    id: id as AttachmentId,
    name,
    mime: "image/png",
    size: 2048,
    created_at: "2026-12-09T00:00:00Z",
    has_thumbnail: true,
  };
}

async function show(text: string, streaming = false) {
  const view = render(
    <MessageThreadContext.Provider
      value={{ threadId: "thread_1", workspace: "/work/repo", streaming }}
    >
      <Markdown text={text} interceptHtmlLinks streaming={streaming} />
    </MessageThreadContext.Provider>,
  );
  // Let the resolve promises settle.
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
  return view;
}

beforeEach(() => {
  closePreview();
  navigate({ kind: "thread", threadId: "thread_1" });
  takePendingIdePath();
});

afterEach(() => {
  cleanup();
  resolved.calls.length = 0;
  resolved.answers.clear();
  fetched.length = 0;
});

describe("images an agent shows by path (ADR-128)", () => {
  it("loads a local image through the thread's daemon and its blob", async () => {
    resolved.answers.set("/tmp/shot.png", { state: "ready", blob: blob("b_shot", "shot.png") });
    const { container } = await show("Here it is:\n\n![the login page](/tmp/shot.png)");
    expect(resolved.calls).toEqual([["thread_1", "/tmp/shot.png"]]);
    const image = container.querySelector(".md-img-frame img");
    expect(image?.getAttribute("src")).toBe("blob:b_shot");
    // The frame shows the daemon's preview, never the path itself.
    expect(fetched).toContainEqual({ id: "b_shot", thumbnail: true });
    expect(container.innerHTML).not.toContain("/tmp/shot.png");
  });

  it("keeps the backslashes of a Windows path", async () => {
    await show("![x](C:\\Users\\me\\.cache\\shot.png)");
    expect(resolved.calls).toEqual([["thread_1", "C:\\Users\\me\\.cache\\shot.png"]]);
  });

  it("waits for a message still being written", async () => {
    const { container } = await show("![x](/tmp/shot.png)", true);
    expect(resolved.calls).toEqual([]);
    expect(container.querySelector(".md-img-frame")).not.toBeNull();
  });

  it("leaves a web image as it was", async () => {
    const { container } = await show("![logo](https://example.com/logo.png)");
    expect(resolved.calls).toEqual([]);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(
      "https://example.com/logo.png",
    );
  });

  it("names a file it cannot show, quietly", async () => {
    resolved.answers.set("/tmp/huge.png", {
      state: "unavailable",
      reason: "too_large",
      name: "huge.png",
    });
    const { container } = await show("![x](/tmp/huge.png)");
    const fallback = container.querySelector(".md-img-missing");
    expect(fallback?.textContent).toContain("huge.png");
    expect(fallback?.textContent).toMatch(/Too large/);
    expect(container.querySelector("img")).toBeNull();
  });

  it("opens the viewer and steps through the message's images", async () => {
    resolved.answers.set("/tmp/a.png", { state: "ready", blob: blob("b_a", "a.png") });
    resolved.answers.set("/tmp/b.png", { state: "ready", blob: blob("b_b", "b.png") });
    await show("![first](/tmp/a.png)\n\n![second](/tmp/b.png)");
    fireEvent.click(screen.getByRole("button", { name: /second/ }));
    await screen.findByRole("heading", { name: "b.png" });
    const dialog = screen.getByRole("dialog");
    expect(dialog.textContent).toContain("b.png");
    expect(dialog.textContent).toMatch(/2 of 2/);
    fireEvent.keyDown(dialog, { key: "ArrowLeft" });
    expect((await screen.findByRole("dialog")).textContent).toContain("a.png");
  });
});

describe("file references (ADR-128)", () => {
  it("opens a workspace file in the IDE at its line", async () => {
    const { container } = await show("See [/work/repo/src/http.ts:42](/work/repo/src/http.ts:42).");
    expect(container.querySelector("a")).toBeNull();
    const ref = container.querySelector(".md-file-ref") as HTMLElement;
    expect(ref.textContent).toBe("http.ts:42");
    fireEvent.click(ref);
    expect(getState().ui.pendingIdePath).toBe("src/http.ts");
    expect(getState().ui.pendingIdeLine).toBe(42);
  });

  it("opens from the keyboard and keeps its own words", async () => {
    const { container } = await show("The [client](src/http.ts#L7) retries.");
    const ref = container.querySelector(".md-file-ref") as HTMLElement;
    expect(ref.textContent).toBe("client");
    fireEvent.keyDown(ref, { key: "Enter" });
    expect(getState().ui.pendingIdePath).toBe("src/http.ts");
    expect(getState().ui.pendingIdeLine).toBe(7);
  });

  it("never hands a modifier-click to the browser", async () => {
    const { container } = await show("[a](/work/repo/a.ts)");
    const ref = container.querySelector(".md-file-ref") as HTMLElement;
    const event = new MouseEvent("click", { bubbles: true, cancelable: true, metaKey: true });
    act(() => {
      ref.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
  });

  it("opens a page in Preview", async () => {
    const { container } = await show("[report](/work/repo/out/report.html)");
    fireEvent.click(container.querySelector(".md-file-ref") as HTMLElement);
    expect(getState().ui.preview).toEqual({ threadId: "thread_1", path: "out/report.html" });
  });

  it("copies a path outside the workspace", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.assign(navigator, { clipboard: { writeText } });
    const { container } = await show("[log](C:\\Users\\me\\AppData\\Local\\Temp\\run.log)");
    const ref = container.querySelector(".md-file-ref") as HTMLElement;
    expect(ref.hasAttribute("data-outside")).toBe(true);
    fireEvent.click(ref);
    expect(writeText).toHaveBeenCalledWith("C:\\Users\\me\\AppData\\Local\\Temp\\run.log");
    expect(getState().ui.pendingIdePath).toBeNull();
  });

  it("opens an image reference in the viewer", async () => {
    resolved.answers.set("/tmp/shot.png", { state: "ready", blob: blob("b_shot", "shot.png") });
    const { container } = await show("Saved to [shot.png](/tmp/shot.png).");
    fireEvent.click(container.querySelector(".md-file-ref") as HTMLElement);
    await screen.findByRole("heading", { name: "shot.png" });
    expect(screen.getByRole("dialog").textContent).toContain("shot.png");
  });

  describe("a slow image", () => {
    /** The links of a message whose first image the daemon has not answered for. */
    async function slow(rest: string) {
      let answer = () => {};
      resolved.answers.set(
        "/tmp/slow.png",
        new Promise((resolve) => {
          answer = () => resolve({ state: "ready", blob: blob("b_slow", "slow.png") });
        }),
      );
      const { container } = await show(`[slow](/tmp/slow.png) ${rest}`);
      const [first, second] = container.querySelectorAll<HTMLElement>(".md-file-ref");
      fireEvent.click(first as HTMLElement);
      return {
        second: second as HTMLElement,
        arrive: () =>
          act(async () => {
            answer();
            await new Promise((resolve) => setTimeout(resolve, 0));
          }),
      };
    }
    const viewer = (name: string) => screen.queryByRole("heading", { name });

    it("still opens when nothing was opened since", async () => {
      const { arrive } = await slow("");
      await arrive();
      expect(await screen.findByRole("heading", { name: "slow.png" })).toBeTruthy();
    });

    it("does not replace an image asked for later", async () => {
      resolved.answers.set("/tmp/b.png", { state: "ready", blob: blob("b_b", "b.png") });
      const { second, arrive } = await slow("[b](/tmp/b.png)");
      fireEvent.click(second);
      await screen.findByRole("heading", { name: "b.png" });
      await arrive();
      expect(viewer("slow.png")).toBeNull();
      expect(viewer("b.png")).toBeTruthy();
    });

    it("does not cover a page or a panel opened later", async () => {
      const page = await slow("[report](/work/repo/out/report.html)");
      fireEvent.click(page.second);
      await page.arrive();
      expect(viewer("slow.png")).toBeNull();
      cleanup();

      const panel = await slow("");
      act(() => setPanelTab("changes"));
      await panel.arrive();
      expect(viewer("slow.png")).toBeNull();
    });
  });

  it("keeps web links as links", async () => {
    const { container } = await show("[docs](https://example.com/docs) and [mail](mailto:a@b.c)");
    expect(container.querySelectorAll("a")).toHaveLength(2);
    expect(container.querySelector(".md-file-ref")).toBeNull();
  });

  it("copies a path in the home folder and never navigates", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.assign(navigator, { clipboard: { writeText } });
    const { container } = await show("[notes](~/notes.md) and [shot](~/shot.png)");
    expect(container.querySelector("a")).toBeNull();
    for (const ref of container.querySelectorAll(".md-file-ref")) fireEvent.click(ref);
    expect(writeText.mock.calls).toEqual([["~/notes.md"], ["~/shot.png"]]);
    expect(resolved.calls).toEqual([]);
    expect(getState().ui.pendingIdePath).toBeNull();
  });
});

describe("paths in inline code (ADR-256)", () => {
  it("open the file at its line and still read as code", async () => {
    const { container } = await show("Fixed in `src/a.ts:42`, not in `useState`.");
    const refs = container.querySelectorAll(".md-file-ref");
    expect(refs).toHaveLength(1);
    expect(refs[0]?.querySelector("code")?.textContent).toBe("src/a.ts:42");
    expect(container.querySelectorAll("code")).toHaveLength(2);
    fireEvent.click(refs[0] as HTMLElement);
    expect(getState().ui.pendingIdePath).toBe("src/a.ts");
    expect(getState().ui.pendingIdeLine).toBe(42);
  });

  it("stay one reference inside a link, and plain in a code block", async () => {
    const { container } = await show(
      "[`src/a.ts`](/work/repo/src/b.ts) [`src/c.ts`](https://example.com)\n\n```\nsrc/d.ts\n```",
    );
    expect(container.querySelectorAll(".md-file-ref")).toHaveLength(1);
    fireEvent.click(container.querySelector(".md-file-ref") as HTMLElement);
    expect(getState().ui.pendingIdePath).toBe("src/b.ts");
    expect(container.querySelectorAll("a")).toHaveLength(1);
  });

  it("do not ask the daemon for an image no message shows", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.assign(navigator, { clipboard: { writeText } });
    const { container } = await show("Saved to `/tmp/shot.png`.");
    fireEvent.click(container.querySelector(".md-file-ref") as HTMLElement);
    expect(resolved.calls).toEqual([]);
    expect(writeText).toHaveBeenCalledWith("/tmp/shot.png");
  });

  it("do not open while the text is being selected", async () => {
    const { container } = await show("See `src/a.ts`.");
    const ref = container.querySelector(".md-file-ref") as HTMLElement;
    window.getSelection()?.selectAllChildren(ref);
    fireEvent.click(ref);
    expect(getState().ui.pendingIdePath).toBeNull();
    window.getSelection()?.removeAllRanges();
  });

  it("are plain code outside a thread", () => {
    const { container } = render(<Markdown text="See `src/a.ts:42`." />);
    expect(container.querySelector(".md-file-ref")).toBeNull();
    expect(container.querySelector("code")?.textContent).toBe("src/a.ts:42");
  });
});
