// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PREVIEW_CSP_META, PREVIEW_SANDBOX } from "@/features/preview/htmlPreview";
import type {
  ClientRequest,
  ForgeArtifact,
  ForgeArtifactChunk,
  ForgeCommit,
  ResponseBody,
} from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { PrApiProvider } from "../route/usePrRoute";
import { ForgeApi } from "../store";
import { PrArtifacts } from "./index";
import { ARTIFACT_CSP, isolateArtifactPage, loadArtifactPage } from "./page";

await ensureNamespaces(["pullRequests", "preview", "thread"]);
// Loaded ahead, so no case waits for the lazy tab's code.
await import("./ArtifactsTab");

const HEAD = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
const EARLIER = "1111111111111111111111111111111111111111";

const repo = {
  forge: "github" as const,
  base_url: "https://github.com",
  owner: "acme",
  repo: "widget",
};

/** Serves `files` in parts of `part` characters, as the daemon does. */
function reader(files: Record<string, string>, part = 7) {
  return vi.fn(async (path: string, offset: number): Promise<ForgeArtifactChunk> => {
    const text = files[path];
    if (text === undefined) throw new Error("the artifact has no such file");
    const end = Math.min(text.length, offset + part);
    return {
      path,
      size_bytes: text.length,
      offset,
      data_base64: btoa(text.slice(offset, end)),
      next_offset: end < text.length ? end : null,
    };
  });
}

afterEach(cleanup);

describe("an artifact page", () => {
  it("is put together from the artifact and gets no network", async () => {
    const read = reader({
      "report/index.html":
        '<link rel="stylesheet" href="../style.css"><script src="https://cdn.example.com/x.js"></script><p>Hi</p>',
      "style.css": "p{color:red}",
    });
    const { document } = await loadArtifactPage("report/index.html", read);
    const html = document?.srcdoc ?? "";
    expect(html).toContain("p{color:red}");
    const page = new DOMParser().parseFromString(html, "text/html");
    const policies = [
      ...page.head.querySelectorAll('meta[http-equiv="Content-Security-Policy"]'),
    ].map((meta) => meta.getAttribute("content"));
    // A browser enforces every policy, so the strict one decides.
    expect(policies).toContain(ARTIFACT_CSP);
    expect(html.indexOf(ARTIFACT_CSP)).toBeLessThan(html.indexOf("cdn.example.com"));
    for (const wide of ["http:", "https:", "ws:", "wss:", "'self'", "*"]) {
      expect(ARTIFACT_CSP).not.toContain(wide);
    }
  });

  it("is refused without the preview's own policy in front", () => {
    expect(() => isolateArtifactPage(`<p>x</p>${PREVIEW_CSP_META}`)).toThrow();
  });

  it("counts a file the artifact does not have and still shows", async () => {
    const loaded = await loadArtifactPage(
      "index.html",
      reader({ "index.html": '<img src="gone.png"><p>Hi</p>' }),
    );
    expect(loaded.document?.missing).toEqual(["gone.png"]);
  });

  it("stops at an oversized file after its first part", async () => {
    const read = vi.fn(async (path: string) => ({
      path,
      size_bytes: 9 * 1024 * 1024,
      offset: 0,
      data_base64: btoa("x"),
      next_offset: 1,
    }));
    const loaded = await loadArtifactPage("index.html", read);
    expect(loaded.document).toBeNull();
    expect(loaded.failure?.kind).toBe("documentTooLarge");
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("does not follow a reply whose parts do not add up", async () => {
    const read = vi.fn(async (path: string, offset: number) => ({
      path,
      size_bytes: 10,
      offset,
      data_base64: "",
      next_offset: offset,
    }));
    const loaded = await loadArtifactPage("index.html", read);
    expect(loaded.document).toBeNull();
    expect(read).toHaveBeenCalledTimes(1);
  });
});

describe("the Artifacts tab", () => {
  const artifact = (change: Partial<ForgeArtifact>): ForgeArtifact => ({
    artifact_id: "9001",
    name: "report",
    source: "CI",
    web_url: "https://github.com/acme/widget/actions/runs/502",
    size_bytes: 2_400_000,
    created_at: null,
    expires_at: null,
    expired: false,
    ...change,
  });
  const commit = (sha: string, title: string): ForgeCommit => ({
    sha,
    title,
    body: null,
    author: "Alice",
    author_login: null,
    authored_at: null,
    web_url: null,
  });

  /** Serves each account's own list; the first render uses `acct_1`. */
  function show(lists: Record<string, ForgeArtifact[]>) {
    const read = reader({ "index.html": "<p>Hi</p>", "about.html": "<p>About</p>" });
    const request = vi.fn(async (body: ClientRequest): Promise<ResponseBody> => {
      switch (body.type) {
        case "forge_list_pr_artifacts":
          return {
            type: "forge_pr_artifacts",
            artifacts: {
              repo,
              number: 7,
              revision: body.revision ?? HEAD,
              artifacts: lists[body.account_id ?? ""] ?? [],
              truncated: false,
            },
          };
        case "forge_open_pr_artifact":
          return {
            type: "forge_pr_artifact_contents",
            contents: {
              artifact_id: body.artifact_id,
              entries: [
                { path: "index.html", size_bytes: 9, previewable: true },
                { path: "about.html", size_bytes: 12, previewable: true },
                { path: "app.js", size_bytes: 3, previewable: false },
              ],
              total: 3,
            },
          };
        case "forge_read_pr_artifact":
          return { type: "forge_pr_artifact_chunk", chunk: await read(body.path, body.offset) };
        default:
          throw new Error(`unexpected ${body.type}`);
      }
    });
    const forge = new ForgeApi(request);
    const api = () => forge;
    const tab = (accountId: string) => (
      <PrApiProvider value={api}>
        <PrArtifacts
          repo={repo}
          number={7}
          accountId={accountId}
          head={HEAD}
          commits={[commit(EARLIER, "Start"), commit(HEAD, "Finish")]}
        />
      </PrApiProvider>
    );
    const view = render(tab("acct_1"));
    return { request, as: (accountId: string) => view.rerender(tab(accountId)) };
  }

  it("opens the first page in the sandboxed frame and another one on a click", async () => {
    const { request } = show({ acct_1: [artifact({})] });
    fireEvent.click(await screen.findByRole("button", { name: "Open report" }));
    const frame = await screen.findByTitle("Preview of index.html");
    expect(frame.getAttribute("sandbox")).toBe(PREVIEW_SANDBOX);
    expect(frame.getAttribute("srcdoc")).toContain(ARTIFACT_CSP);
    expect(screen.queryByRole("button", { name: "app.js" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "about.html" }));
    expect(await screen.findByTitle("Preview of about.html")).toBeTruthy();
    const opened = request.mock.calls.map(([body]) => body);
    expect(opened).toContainEqual({
      type: "forge_open_pr_artifact",
      account_id: "acct_1",
      repo,
      number: 7,
      revision: HEAD,
      artifact_id: "9001",
    });
    // The daemon refuses a request without an account when two share the host.
    expect(new Set(opened.map((body) => body.type))).toEqual(
      new Set(["forge_list_pr_artifacts", "forge_open_pr_artifact", "forge_read_pr_artifact"]),
    );
    for (const body of opened) expect(body).toMatchObject({ account_id: "acct_1" });
  });

  it("leaves one account's artifact when the page acts with another", async () => {
    const { request, as } = show({
      acct_1: [artifact({})],
      acct_2: [artifact({ artifact_id: "9002", name: "coverage" })],
    });
    fireEvent.click(await screen.findByRole("button", { name: "Open report" }));
    await screen.findByTitle("Preview of index.html");

    request.mockClear();
    as("acct_2");
    expect(screen.queryByTitle("Preview of index.html")).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Open coverage" }));
    await screen.findByTitle("Preview of index.html");
    expect(screen.queryByText("report")).toBeNull();
    const sent = request.mock.calls.map(([body]) => body);
    expect(sent).toContainEqual(
      expect.objectContaining({ type: "forge_open_pr_artifact", artifact_id: "9002" }),
    );
    for (const body of sent) expect(body).toMatchObject({ account_id: "acct_2" });
  });

  it("offers no way to open an expired artifact", async () => {
    show({ acct_1: [artifact({ expired: true })] });
    expect(await screen.findByText(/Expired/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open report" })).toBeNull();
  });
});
