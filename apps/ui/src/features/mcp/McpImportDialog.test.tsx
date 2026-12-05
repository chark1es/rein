// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpImportPreview } from "@/gen";
import { stubPhoneLayout, stubPopupApis } from "@/test/popups";

const mcp = vi.hoisted(() => ({
  previewMcpImport: vi.fn(),
  applyMcpImport: vi.fn(),
}));

vi.mock("@/lib/store/appStore", () => ({
  pushToast: vi.fn(),
  useApp: (selector: (state: unknown) => unknown) => selector({ hosts: {}, localHostId: null }),
}));

vi.mock("@/features/mcp/store", () => ({
  applyMcpImport: mcp.applyMcpImport,
  loadMcpTools: vi.fn(),
  previewMcpImport: mcp.previewMcpImport,
  removeMcpServer: vi.fn(),
  resolveMcpConflict: vi.fn(),
  shareMcpServer: vi.fn(),
  testMcpTool: vi.fn(),
  upsertMcpServer: vi.fn(),
  useMcp: () => ({}),
}));

import { McpImportDialog } from "./McpDialogs";

function preview(name: string): McpImportPreview {
  return {
    harness: "claude_code",
    origins: ["~/.claude.json"],
    candidates: [
      {
        name,
        transport: { type: "stdio", command: "npx", args: [], cwd: null, env_keys: [] },
        origin: "~/.claude.json",
        existing: false,
      },
    ],
    conflicts: [],
  };
}

beforeEach(() => {
  stubPopupApis();
  stubPhoneLayout(false);
  mcp.previewMcpImport.mockReset();
  mcp.applyMcpImport.mockReset();
});

afterEach(cleanup);

describe("MCP import", () => {
  it("drops the old preview and shows read placeholders on a second read, not Importing…", async () => {
    mcp.previewMcpImport.mockResolvedValueOnce(preview("github"));
    let finish: (value: McpImportPreview) => void = () => undefined;
    mcp.previewMcpImport.mockReturnValueOnce(
      new Promise<McpImportPreview>((resolve) => {
        finish = resolve;
      }),
    );
    render(<McpImportDialog open initialHarness="claude_code" onClose={() => undefined} />);

    fireEvent.click(screen.getByRole("button", { name: "Read config" }));
    expect(await screen.findByText("github")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Read config" }));
    await waitFor(() => expect(screen.queryByText("github")).toBeNull());
    expect(document.querySelector('.q-skel-wait[aria-busy="true"] .q-li')).not.toBeNull();
    expect(screen.queryByText("Importing…")).toBeNull();

    await act(async () => finish(preview("linear")));
    expect(await screen.findByText("linear")).toBeTruthy();
    expect(document.querySelector('.q-skel-wait[aria-busy="true"]')).toBeNull();
  });

  it("says Importing… only while importing", async () => {
    mcp.previewMcpImport.mockResolvedValueOnce(preview("github"));
    mcp.applyMcpImport.mockReturnValueOnce(new Promise(() => undefined));
    render(<McpImportDialog open initialHarness="claude_code" onClose={() => undefined} />);
    fireEvent.click(screen.getByRole("button", { name: "Read config" }));
    fireEvent.click(await screen.findByRole("button", { name: "Import 1 server" }));
    expect(await screen.findByText("Importing…")).toBeTruthy();
    expect(document.querySelector('.q-skel-wait[aria-busy="true"]')).toBeNull();
  });
});
