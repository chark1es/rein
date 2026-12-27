// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";
import { lastToast } from "@/test/toasts";

const client = vi.hoisted(() => ({
  request: vi.fn(),
  fsDownload: false,
  ownsDownload: () => true,
  onBinary: () => () => undefined,
  getSnapshot: () => ({ status: "online" }),
  onSessionEnd: () => () => undefined,
  onStatus: () => () => undefined,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
}));

import {
  absolutePath,
  copyPath,
  decodeBase64,
  downloadWorkspaceFile,
  isMarkdownPath,
} from "./fileActions";

await ensureNamespaces(["ide"]);

function fsFile(patch: Record<string, unknown>) {
  return {
    type: "fs_file",
    file: {
      path: "docs/notes.md",
      content: null,
      etag: null,
      encoding: "utf-8",
      size_bytes: 5,
      binary: false,
      truncated: false,
      bytes_base64: null,
      bytes_omitted: null,
      content_omitted: null,
      modified_at: null,
      hint: null,
      ...patch,
    },
  };
}

describe("file action helpers", () => {
  it("knows Markdown files by extension, ignoring a query or fragment", () => {
    expect(isMarkdownPath("README.md")).toBe(true);
    expect(isMarkdownPath("docs/Guide.MARKDOWN")).toBe(true);
    expect(isMarkdownPath("page.mdx#intro")).toBe(true);
    expect(isMarkdownPath("notes.md.txt")).toBe(false);
    expect(isMarkdownPath("index.html")).toBe(false);
  });

  it("builds absolute paths in the workspace's own separator style", () => {
    expect(absolutePath("/work/api/", "src/main.rs")).toBe("/work/api/src/main.rs");
    expect(absolutePath("/work/api", "")).toBe("/work/api");
    expect(absolutePath("C:\\code\\api", "src/main.rs")).toBe("C:\\code\\api\\src\\main.rs");
  });

  it("decodes base64 to the exact bytes", () => {
    expect(Array.from(decodeBase64(btoa("hi\u0000\u00ff")))).toEqual([104, 105, 0, 255]);
  });
});

describe("copyPath", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("copies and says so, or says the clipboard refused", async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    await copyPath("/work/api/src/main.rs");
    expect(writeText).toHaveBeenCalledWith("/work/api/src/main.rs");
    expect(lastToast()).toMatchObject({ title: "Path copied", variant: "success" });

    writeText.mockRejectedValueOnce(new Error("denied"));
    await copyPath("x");
    expect(lastToast()?.variant).toBe("error");
  });
});

describe("downloadWorkspaceFile", () => {
  beforeEach(() => {
    client.request.mockReset();
    vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: vi.fn(() => "blob:x") }));
    URL.revokeObjectURL = vi.fn();
  });
  afterEach(() => vi.unstubAllGlobals());

  it("asks for the bytes and saves them under the file's name", async () => {
    client.request.mockResolvedValue(fsFile({ bytes_base64: btoa("hello") }));
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => undefined);
    const saved = await downloadWorkspaceFile("host_a", "/work/api", "docs/notes.md");
    expect(saved).toBe(true);
    expect(client.request).toHaveBeenCalledWith({
      type: "fs_read",
      host: "host_a",
      workspace: "/work/api",
      path: "docs/notes.md",
      bytes_base64: true,
    });
    const link = click.mock.contexts[0] as HTMLAnchorElement;
    expect(link.download).toBe("notes.md");
    expect(link.isConnected).toBe(false);
    click.mockRestore();
  });

  it("refuses a file past the read cap rather than saving part of it", async () => {
    client.request.mockResolvedValue(fsFile({ bytes_omitted: "too_large" }));
    expect(await downloadWorkspaceFile("host_a", "/work/api", "big.bin")).toBe(false);
    expect(lastToast()?.variant).toBe("error");
    expect(lastToast()?.title).toBe("big.bin is too large to download here. The limit is 360 KiB.");
  });

  it("streams the file from a daemon that can, whatever its size", async () => {
    client.fsDownload = true;
    client.request.mockResolvedValue({
      type: "fs_download",
      name: "empty.log",
      size: 0,
      stream_id: 4,
    });
    const click = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => undefined);
    expect(await downloadWorkspaceFile("host_a", "/work/api", "logs/empty.log")).toBe(true);
    expect(client.request).toHaveBeenCalledWith({
      type: "fs_download",
      host: "host_a",
      workspace: "/work/api",
      path: "logs/empty.log",
    });
    expect((click.mock.contexts[0] as HTMLAnchorElement).download).toBe("empty.log");
    click.mockRestore();
    client.fsDownload = false;
  });

  it("says why a failed read could not be saved", async () => {
    client.request.mockRejectedValue(new Error("gone"));
    expect(await downloadWorkspaceFile("host_a", "/work/api", "a.txt")).toBe(false);
    expect(lastToast()?.variant).toBe("error");
  });
});
