// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { HarnessKind, McpImportCandidate, McpImportConflict } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { stubPhoneLayout, stubPopupApis } from "@/test/popups";
import type { McpHarnessScan } from "./store";

const mcp = vi.hoisted(() => ({
  detectMcpImports: vi.fn(),
  applyMcpImport: vi.fn(),
  resolveMcpConflict: vi.fn(),
  servers: [] as { name: string }[],
}));

vi.mock("@/lib/store/appStore", () => ({
  pushToast: vi.fn(),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ hosts: { host_a: { name: "DESK" } }, localHostId: "host_a" }),
}));

vi.mock("@/features/mcp/store", () => ({
  applyMcpImport: mcp.applyMcpImport,
  detectMcpImports: mcp.detectMcpImports,
  getMcpState: () => ({ servers: mcp.servers }),
  loadMcpServers: vi.fn(),
  loadMcpTools: vi.fn(),
  removeMcpServer: vi.fn(),
  resolveMcpConflict: mcp.resolveMcpConflict,
  shareMcpServer: vi.fn(),
  testMcpTool: vi.fn(),
  thisHub: () => "the hub at the press",
  createMcpServer: vi.fn(),
  mcpEditsSupported: () => true,
  updateMcpServer: vi.fn(),
  useDetectedMcpImports: () => null,
  useMcp: (selector: (state: unknown) => unknown) => selector({ servers: mcp.servers }),
}));

import { McpImportDialog, McpServerDialog } from "./McpDialogs";

await ensureNamespaces(["dialogs", "library"]);

const HUB = "the hub at the press";

function candidate(
  name: string,
  command = "npx",
  existing = false,
  envKeys: string[] = [],
): McpImportCandidate {
  return {
    name,
    transport: { type: "stdio", command, args: [], cwd: null, env_keys: envKeys },
    origin: "~/.claude.json",
    existing,
  };
}

function conflict(name: string, command: string): McpImportConflict {
  return {
    name,
    existing: { type: "stdio", command: "mine", args: [], cwd: null, env_keys: [] },
    incoming: { type: "stdio", command, args: [], cwd: null, env_keys: [] },
    options: [
      { action: "keep_mine" },
      { action: "use_theirs" },
      { action: "rename", name: `${name}-2` },
      { action: "skip" },
    ],
  };
}

function scan(
  harness: HarnessKind,
  candidates: McpImportCandidate[] = [],
  conflicts: McpImportConflict[] = [],
  selective = true,
): McpHarnessScan {
  return {
    harness,
    preview: { harness, origins: [], candidates, conflicts, selective },
  };
}

/** A daemon that adds every name it is asked for. */
const appliesAll = (_harness: HarnessKind, _workspace: string | null, names: string[]) =>
  Promise.resolve(names);

const boxes = (name: string) =>
  screen.getAllByRole("checkbox", {
    name: new RegExp(`^Import ${name} from`),
  }) as HTMLInputElement[];

async function pick(group: HTMLElement, option: string) {
  fireEvent.click(within(group).getByRole("radio", { name: option }));
}

beforeAll(() => {
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.setPointerCapture ??= () => undefined;
  Element.prototype.releasePointerCapture ??= () => undefined;
});

beforeEach(() => {
  stubPopupApis();
  stubPhoneLayout(false);
  mcp.detectMcpImports.mockReset();
  mcp.applyMcpImport.mockReset();
  mcp.resolveMcpConflict.mockReset();
  mcp.servers = [];
});

afterEach(cleanup);

describe("MCP import", () => {
  it("scans every harness on open and lists the same server once", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github"), candidate("already", "npx", true)]),
      scan("codex", [candidate("github"), candidate("linear")]),
      scan("opencode"),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);

    expect(mcp.detectMcpImports).toHaveBeenCalledWith(null);
    await screen.findByText("linear");
    expect(screen.queryByText("already")).toBeNull();
    expect(
      screen.getByRole("checkbox", { name: "Import github from Claude Code and Codex" }),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Found in the harness config files on DESK. Nothing changes until you import.",
      ),
    ).toBeTruthy();
  });

  it("keeps different configs under one name apart, and only one checked", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github", "npx-a")]),
      scan("codex", [candidate("github", "npx-b")]),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("npx-b");
    const [claude, codex] = boxes("github");
    expect(claude?.checked).toBe(true);
    expect(codex?.checked).toBe(false);
    if (codex) fireEvent.click(codex);
    expect(boxes("github").map((box) => box.checked)).toEqual([false, true]);
  });

  it("imports only the checked servers, from the first harness that has each", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github"), candidate("figma")]),
      scan("codex", [candidate("github"), candidate("linear")]),
    ]);
    mcp.applyMcpImport.mockImplementation(appliesAll);
    const onClose = vi.fn();
    const onImported = vi.fn();
    render(<McpImportDialog open onClose={onClose} onImported={onImported} />);
    await screen.findByText("figma");
    const figma = boxes("figma")[0];
    if (figma) fireEvent.click(figma);

    fireEvent.click(screen.getByRole("button", { name: "Import 2 servers" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(mcp.applyMcpImport).toHaveBeenCalledWith("claude_code", null, ["github"], HUB);
    expect(mcp.applyMcpImport).toHaveBeenCalledWith("codex", null, ["linear"], HUB);
    expect(onImported).toHaveBeenCalledWith("github");
  });

  it("imports one name at a time from a daemon that ignores names", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github"), candidate("figma")], [], false),
    ]);
    mcp.resolveMcpConflict.mockResolvedValue(true);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("figma");
    const figma = boxes("figma")[0];
    if (figma) fireEvent.click(figma);

    fireEvent.click(screen.getByRole("button", { name: "Import 1 server" }));
    await waitFor(() => expect(mcp.resolveMcpConflict).toHaveBeenCalledTimes(1));
    expect(mcp.resolveMcpConflict).toHaveBeenCalledWith(
      "claude_code",
      "github",
      { action: "use_theirs" },
      null,
      "import",
      HUB,
    );
    expect(mcp.applyMcpImport).not.toHaveBeenCalled();
  });

  it("renames a conflict with the daemon's suggestion, refuses a taken name, and uses the scanned folder", async () => {
    mcp.servers = [{ name: "playwright" }, { name: "github" }];
    mcp.detectMcpImports
      .mockResolvedValueOnce([scan("claude_code")])
      .mockResolvedValueOnce([scan("codex", [], [conflict("playwright", "npx-b")])]);
    mcp.resolveMcpConflict.mockResolvedValue(true);
    const onClose = vi.fn();
    const onImported = vi.fn();
    render(<McpImportDialog open onClose={onClose} onImported={onImported} />);
    await screen.findByText("No new servers found.");

    const folder = screen.getByLabelText("Also scan a project folder");
    fireEvent.change(folder, { target: { value: "~/p" } });
    fireEvent.click(screen.getByRole("button", { name: "Scan" }));
    await screen.findByText("Different in Codex ·", { exact: false });
    fireEvent.change(folder, { target: { value: "~/edited" } });

    await pick(
      screen.getByRole("group", { name: /^Resolution for playwright from Codex/ }),
      "Rename theirs",
    );
    const rename = screen.getByLabelText("New name for playwright from Codex") as HTMLInputElement;
    expect(rename.value).toBe("playwright-2");
    fireEvent.change(rename, { target: { value: "GitHub" } });
    expect(screen.getByRole("button", { name: "Import 1 server" })).toHaveProperty(
      "disabled",
      true,
    );
    expect(rename.getAttribute("aria-invalid")).toBe("true");
    const why = document.getElementById(rename.getAttribute("aria-describedby") ?? "");
    expect(why?.textContent).toBe("That name is taken");
    fireEvent.change(rename, { target: { value: "playwright-b" } });
    fireEvent.click(screen.getByRole("button", { name: "Import 1 server" }));

    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(mcp.resolveMcpConflict).toHaveBeenCalledWith(
      "codex",
      "playwright",
      { action: "rename", name: "playwright-b" },
      "~/p",
      "conflict",
      HUB,
    );
    expect(onImported).toHaveBeenCalledWith("playwright-b");
  });

  it("never merges configs that hold secrets, which may be different accounts'", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github", "npx", false, ["GITHUB_TOKEN"])]),
      scan("codex", [candidate("github", "npx", false, ["GITHUB_TOKEN"])]),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByRole("checkbox", { name: "Import github from Codex" });
    expect(boxes("github").map((box) => box.checked)).toEqual([true, false]);
  });

  it("offers only a harness's first conflicting entry for a name", async () => {
    mcp.servers = [{ name: "github" }, { name: "linear" }];
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan(
        "claude_code",
        [candidate("github", "npx-a", true)],
        [conflict("github", "npx-b"), conflict("linear", "npx-c"), conflict("linear", "npx-d")],
      ),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("npx-c");
    // rein already matches the first github entry; the later file is not offered.
    expect(screen.queryByText("npx-b")).toBeNull();
    expect(screen.queryByText("npx-d")).toBeNull();
  });

  it("reads again after a partial failure so only what is left is listed", async () => {
    mcp.detectMcpImports
      .mockResolvedValueOnce([
        scan("claude_code", [candidate("github")]),
        scan("codex", [candidate("linear")]),
      ])
      .mockResolvedValueOnce([scan("codex", [candidate("linear")])]);
    mcp.applyMcpImport.mockImplementationOnce(appliesAll).mockResolvedValueOnce(null);
    const onClose = vi.fn();
    render(<McpImportDialog open onClose={onClose} />);
    fireEvent.click(await screen.findByRole("button", { name: "Import 2 servers" }));

    expect(await screen.findByText("Some servers were not imported.")).toBeTruthy();
    expect(mcp.detectMcpImports).toHaveBeenCalledTimes(2);
    expect(screen.queryByText("github")).toBeNull();
    expect(screen.getByRole("button", { name: "Import 1 server" })).toHaveProperty(
      "disabled",
      false,
    );
    expect(onClose).not.toHaveBeenCalled();
  });

  it("keeps the user's choices through the scan after a failed import", async () => {
    const found = () => [
      scan("claude_code", [candidate("github", "npx-a"), candidate("figma")]),
      scan("codex", [candidate("github", "npx-b")]),
    ];
    mcp.detectMcpImports.mockResolvedValueOnce(found()).mockResolvedValueOnce(found());
    mcp.applyMcpImport.mockResolvedValue(null);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("npx-b");
    const codex = boxes("github")[1];
    if (codex) fireEvent.click(codex);
    const figma = boxes("figma")[0];
    if (figma) fireEvent.click(figma);
    fireEvent.click(screen.getByRole("button", { name: "Import 1 server" }));

    expect(await screen.findByText("Some servers were not imported.")).toBeTruthy();
    expect(mcp.applyMcpImport).toHaveBeenCalledWith("codex", null, ["github"], HUB);
    expect(boxes("github").map((box) => box.checked)).toEqual([false, true]);
    expect(boxes("figma")[0]?.checked).toBe(false);
  });

  it("drops a settled rename from the choices kept after another item fails", async () => {
    mcp.servers = [{ name: "a" }, { name: "b" }];
    const found = () => [scan("claude_code", [], [conflict("a", "npx-a"), conflict("b", "npx-b")])];
    mcp.detectMcpImports.mockResolvedValueOnce(found()).mockResolvedValueOnce(found());
    mcp.resolveMcpConflict.mockImplementation((_harness: HarnessKind, name: string) => {
      if (name === "a") mcp.servers = [...mcp.servers, { name: "a-2" }];
      return Promise.resolve(name === "a");
    });
    render(<McpImportDialog open onClose={() => undefined} />);
    await pick(
      await screen.findByRole("group", { name: /^Resolution for a from/ }),
      "Rename theirs",
    );
    await pick(screen.getByRole("group", { name: /^Resolution for b from/ }), "Use theirs");
    fireEvent.click(screen.getByRole("button", { name: "Import 2 servers" }));

    expect(await screen.findByText("Some servers were not imported.")).toBeTruthy();
    // The rename to a-2 worked, so it is not offered again as a taken name.
    expect(screen.queryByText("That name is taken")).toBeNull();
    expect(
      within(screen.getByRole("group", { name: /^Resolution for a from Claude Code/ })).getByRole(
        "radio",
        { name: "Keep mine", checked: true },
      ),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Import 1 server" })).toHaveProperty(
      "disabled",
      false,
    );
  });

  it("counts a checked name missing from the import reply as not imported", async () => {
    mcp.detectMcpImports.mockResolvedValue([
      scan("claude_code", [candidate("github"), candidate("figma")]),
    ]);
    mcp.applyMcpImport.mockResolvedValue(["github"]);
    const onClose = vi.fn();
    render(<McpImportDialog open onClose={onClose} />);
    fireEvent.click(await screen.findByRole("button", { name: "Import 2 servers" }));
    expect(await screen.findByText("Some servers were not imported.")).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("names a server that rein got since the scan, and not one it just imported", async () => {
    mcp.detectMcpImports.mockResolvedValue([
      scan("claude_code", [candidate("github"), candidate("figma")]),
    ]);
    mcp.applyMcpImport.mockResolvedValue(["github"]);
    render(<McpImportDialog open onClose={() => undefined} />);
    const press = await screen.findByRole("button", { name: "Import 2 servers" });
    mcp.servers = [{ name: "github" }, { name: "figma" }];
    fireEvent.click(press);
    expect(await screen.findByText(/rein has a server of that name by now: figma\.$/)).toBeTruthy();
  });

  it("locks the rows while importing", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([scan("claude_code", [candidate("github")])]);
    mcp.applyMcpImport.mockReturnValueOnce(new Promise(() => undefined));
    render(<McpImportDialog open onClose={() => undefined} />);
    fireEvent.click(await screen.findByRole("button", { name: "Import 1 server" }));
    await screen.findByText("Importing…");
    expect(boxes("github")[0]?.disabled).toBe(true);
    expect(screen.getByRole("button", { name: "Cancel" })).toHaveProperty("disabled", false);
  });

  it("leaves a name rein gained since the scan to the next scan on an older daemon", async () => {
    mcp.detectMcpImports.mockResolvedValue([
      scan("claude_code", [candidate("github"), candidate("figma")], [], false),
    ]);
    mcp.resolveMcpConflict.mockImplementation(async (_harness: HarnessKind, name: string) =>
      name === "github" ? "taken" : true,
    );
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("figma");
    fireEvent.click(screen.getByRole("button", { name: "Import 2 servers" }));

    expect(
      await screen.findByText(/rein has a server of that name by now: github\.$/),
    ).toBeTruthy();
    expect(mcp.resolveMcpConflict).toHaveBeenCalledTimes(2);
    expect(mcp.resolveMcpConflict).toHaveBeenCalledWith(
      "claude_code",
      "figma",
      { action: "use_theirs" },
      null,
      "import",
      HUB,
    );
  });

  it("does not list a harness disagreeing with itself as a conflict with rein", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [candidate("github", "npx-a")], [conflict("github", "npx-b")]),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByText("npx-a");
    expect(screen.queryByText("npx-b")).toBeNull();
    expect(screen.getByRole("button", { name: "Import 1 server" })).toBeTruthy();
  });

  it("leaves a reopened dialog alone when an import from an earlier opening ends", async () => {
    let finish: (value: string[]) => void = () => undefined;
    mcp.applyMcpImport.mockReturnValueOnce(
      new Promise<string[]>((resolve) => {
        finish = resolve;
      }),
    );
    mcp.detectMcpImports
      .mockResolvedValueOnce([scan("claude_code", [candidate("github")])])
      .mockResolvedValueOnce([scan("claude_code", [candidate("linear")])]);
    const onClose = vi.fn();
    const view = render(<McpImportDialog open onClose={onClose} />);
    fireEvent.click(await screen.findByRole("button", { name: "Import 1 server" }));
    expect(await screen.findByText("Importing…")).toBeTruthy();

    view.rerender(<McpImportDialog open={false} onClose={onClose} />);
    view.rerender(<McpImportDialog open onClose={onClose} />);
    expect(await screen.findByText("linear")).toBeTruthy();
    await act(async () => finish(["github"]));

    expect(onClose).not.toHaveBeenCalled();
    expect(screen.queryByText("Importing…")).toBeNull();
    expect(screen.getByRole("button", { name: "Import 1 server" })).toHaveProperty(
      "disabled",
      false,
    );
  });

  it("drops the old list and shows placeholders when a project folder is scanned", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([scan("claude_code", [candidate("github")])]);
    let finish: (value: McpHarnessScan[]) => void = () => undefined;
    mcp.detectMcpImports.mockReturnValueOnce(
      new Promise<McpHarnessScan[]>((resolve) => {
        finish = resolve;
      }),
    );
    render(<McpImportDialog open onClose={() => undefined} />);
    expect(await screen.findByText("github")).toBeTruthy();

    fireEvent.change(screen.getByLabelText("Also scan a project folder"), {
      target: { value: " ~/code/api " },
    });
    fireEvent.click(screen.getByRole("button", { name: "Scan" }));
    expect(mcp.detectMcpImports).toHaveBeenLastCalledWith("~/code/api");
    await waitFor(() => expect(screen.queryByText("github")).toBeNull());
    expect(document.querySelector('.q-skel-wait[aria-busy="true"] .q-li')).not.toBeNull();
    expect(screen.queryByText("Importing…")).toBeNull();

    await act(async () => finish([scan("claude_code", [candidate("linear")])]));
    expect(await screen.findByText("linear")).toBeTruthy();
    expect(document.querySelector('.q-skel-wait[aria-busy="true"]')).toBeNull();
  });

  it("reports an unreadable harness next to what the others found", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      { harness: "codex", error: "bad toml" },
      scan("claude_code", [candidate("github")]),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    expect(await screen.findByText("Couldn't read Codex's config.")).toBeTruthy();
    expect(screen.queryByText(/bad toml/)).toBeNull();
    expect(screen.getByText("github")).toBeTruthy();
  });

  it("says what an import does before it is done", async () => {
    mcp.servers = [{ name: "github" }];
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan(
        "claude_code",
        [
          {
            ...candidate("linear"),
            notes: { reads: ["A_TOKEN", "B_TOKEN"], missing: ["B_TOKEN"] },
          },
        ],
        [{ ...conflict("github", "npx-b"), notes: { off: true } }],
      ),
      {
        harness: "codex",
        preview: {
          harness: "codex",
          origins: [],
          candidates: [],
          conflicts: [],
          selective: true,
          skipped: [{ name: "live", origin: "~/.codex/config.toml" }],
        },
      },
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    const box = await screen.findByRole("checkbox", { name: "Import linear from Claude Code" });
    const notes = document.getElementById(box.getAttribute("aria-describedby") ?? "");
    expect(notes?.textContent).toContain("Takes values from environment variables: A_TOKEN");
    expect(notes?.textContent).toContain("Not set on this computer, so left out: B_TOKEN");
    const group = screen.getByRole("group", { name: /^Resolution for github from/ });
    expect(document.getElementById(group.getAttribute("aria-describedby") ?? "")?.textContent).toBe(
      "Off there, so it is imported off.",
    );
    expect(screen.getByText(/does not support WebSocket servers: live$/)).toBeTruthy();
  });

  it("keeps a server that is off in one harness apart from one that is on", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([
      scan("claude_code", [{ ...candidate("github"), notes: { off: true } }]),
      scan("codex", [candidate("github")]),
      scan("opencode", [candidate("github")]),
    ]);
    render(<McpImportDialog open onClose={() => undefined} />);
    await screen.findByRole("checkbox", { name: "Import github from Codex and OpenCode" });
    expect(boxes("github").map((box) => box.checked)).toEqual([true, false]);
  });

  it("says when nothing new was found", async () => {
    mcp.detectMcpImports.mockResolvedValueOnce([scan("claude_code"), scan("codex")]);
    render(<McpImportDialog open onClose={() => undefined} />);
    expect(await screen.findByText("No new servers found.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Import 0 servers" })).toHaveProperty(
      "disabled",
      true,
    );
  });
});

describe("Add MCP server", () => {
  it("always offers import when adding, even with nothing detected", () => {
    const onImport = vi.fn();
    render(<McpServerDialog open server={null} onClose={() => undefined} onImport={onImport} />);
    expect(screen.getByText("Already set up in a harness?")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Import" }));
    expect(onImport).toHaveBeenCalled();
  });
});
