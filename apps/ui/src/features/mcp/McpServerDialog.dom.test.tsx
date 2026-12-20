// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { McpRequest, McpServerView, ResponseBody } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, i18n } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { installPopupStubs } from "@/test/popups";
import { McpServerDialog } from "./McpDialogs";
import {
  loadMcpServers,
  resetMcpStore,
  setMcpEditsForTests,
  setMcpRequesterForTests,
} from "./store";

await ensureNamespaces(["dialogs", "library"]);

const github: McpServerView = {
  id: "srv_github",
  name: "github",
  transport: { type: "stdio", command: "npx", args: [], cwd: null, env_keys: ["GITHUB_TOKEN"] },
  tags: [],
  enabled: { by_harness: [], by_machine: [] },
  status: "ready",
  tool_count: 2,
  last_error: null,
  runs_on: null,
  shared_to: [],
  imported_from: "user",
  updated_at: "2026-12-19T10:00:00.000Z",
  apps_enabled: true,
  revision: "rev_1",
};

let servers: McpServerView[] = [];
let requests: McpRequest[] = [];

function serve(request: McpRequest): Promise<ResponseBody> {
  requests.push(request);
  if (request.type === "list_servers") return Promise.resolve({ type: "mcp_servers", servers });
  if (request.type === "update" && !servers.some((entry) => entry.id === request.id)) {
    return Promise.reject(new ReinRequestError(protoError("not_found", "gone", null)));
  }
  return Promise.reject(new Error(`unexpected ${request.type}`));
}

beforeAll(installPopupStubs);
beforeEach(async () => {
  resetMcpStore();
  store.setState({ ...getState(), localHostId: "atlas" });
  servers = [github];
  requests = [];
  setMcpEditsForTests(true);
  setMcpRequesterForTests(serve);
  await loadMcpServers({ force: true });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  setMcpRequesterForTests(null);
  setMcpEditsForTests(null);
});

/** Another window, the phone or sync changes the list this computer reads. */
async function elsewhere(next: McpServerView[]) {
  servers = next;
  await act(async () => {
    await loadMcpServers({ force: true });
  });
}

function saveButton(): HTMLButtonElement {
  return screen.getByRole("button", { name: i18n.t("common:saveChanges") }) as HTMLButtonElement;
}

describe("McpServerDialog editing", () => {
  it("says a server removed elsewhere no longer exists and keeps Save off for good", async () => {
    render(<McpServerDialog open server={github} onClose={() => {}} />);
    expect(saveButton().disabled).toBe(false);

    await elsewhere([]);
    expect(await screen.findByText(i18n.t("dialogs:mcp.server.problems.gone"))).toBeTruthy();
    expect(saveButton().disabled).toBe(true);

    // A new server under the same name is another server.
    await elsewhere([{ ...github, id: "srv_new", revision: "rev_9" }]);
    expect(screen.getByText(i18n.t("dialogs:mcp.server.problems.gone"))).toBeTruthy();
    expect(saveButton().disabled).toBe(true);
    expect(requests.filter((request) => request.type !== "list_servers")).toEqual([]);
  });

  it("offers Reload when the server changed elsewhere, and fills the form from it", async () => {
    render(<McpServerDialog open server={github} onClose={() => {}} />);
    fireEvent.change(screen.getByLabelText(i18n.t("dialogs:mcp.server.command")), {
      target: { value: "mine" },
    });

    await elsewhere([
      {
        ...github,
        transport: {
          type: "stdio",
          command: "theirs",
          args: [],
          cwd: null,
          env_keys: ["GITHUB_TOKEN"],
        },
        revision: "rev_2",
      },
    ]);
    expect(await screen.findByText(i18n.t("dialogs:mcp.server.problems.changed"))).toBeTruthy();
    expect(saveButton().disabled).toBe(true);

    fireEvent.click(screen.getByRole("button", { name: i18n.t("dialogs:mcp.server.reload") }));
    expect(
      (screen.getByLabelText(i18n.t("dialogs:mcp.server.command")) as HTMLInputElement).value,
    ).toBe("theirs");
    expect(screen.queryByText(i18n.t("dialogs:mcp.server.problems.changed"))).toBeNull();
    expect(saveButton().disabled).toBe(false);
  });

  it("a save refused as gone shows the gone state instead of Saved", async () => {
    const onClose = vi.fn();
    render(<McpServerDialog open server={github} onClose={onClose} />);
    fireEvent.change(screen.getByLabelText(i18n.t("dialogs:mcp.server.command")), {
      target: { value: "uvx" },
    });
    // Removed elsewhere, but this list has not heard yet.
    servers = [];
    fireEvent.click(saveButton());

    expect(await screen.findByText(i18n.t("dialogs:mcp.server.problems.gone"))).toBeTruthy();
    expect(onClose).not.toHaveBeenCalled();
    await waitFor(() => expect(saveButton().disabled).toBe(true));
  });

  it("keeps the name read-only on a daemon that cannot rename", async () => {
    setMcpEditsForTests(false);
    render(<McpServerDialog open server={github} onClose={() => {}} />);
    expect(screen.getByLabelText(i18n.t("dialogs:fields.name")).hasAttribute("readonly")).toBe(
      true,
    );
    expect(screen.getByText(i18n.t("dialogs:mcp.server.renameNeedsUpdate"))).toBeTruthy();
  });
});
