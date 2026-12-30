// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import type {
  ClientRequest,
  ForgeAccount,
  ForgeCapabilityEntry,
  ForgeKind,
  ForgeRemote,
  ResponseBody,
} from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => {
  const state = {
    threads: {
      thr_a: { workspace_path: "/work/alpha" },
      thr_b: { workspace_path: "/work/beta" },
    },
  };
  return {
    state,
    requests: [] as ClientRequest[],
    accounts: [] as ForgeAccount[],
    /** The forges the daemon lists. Only their names matter here. */
    offered: [] as ForgeKind[],
    pushToast: vi.fn(),
    // A workspace remote for each of the two checkouts.
    client: {
      request: vi.fn(async (request: ClientRequest): Promise<ResponseBody> => {
        mock.requests.push(request);
        switch (request.type) {
          case "forge_list_accounts":
            return {
              type: "forge_accounts",
              accounts: mock.accounts,
              capabilities: mock.offered.map(
                (forge) => ({ forge, capabilities: {} }) as ForgeCapabilityEntry,
              ),
              linear: null,
            };
          case "forge_detect_repo": {
            const workspace = request.workspace;
            const remote: ForgeRemote = {
              remote: "origin",
              repo:
                workspace === "/work/alpha"
                  ? {
                      forge: "bitbucket",
                      base_url: "https://bitbucket.org",
                      owner: "alpha",
                      repo: "widget",
                    }
                  : {
                      forge: "bitbucket",
                      base_url: "https://bitbucket.org",
                      owner: "beta",
                      repo: "gizmo",
                    },
              url: `git@bitbucket.org:${workspace === "/work/alpha" ? "alpha/widget" : "beta/gizmo"}.git`,
            };
            return { type: "forge_repos", repos: [remote] };
          }
          case "forge_add_account":
            return {
              type: "forge_account",
              account: {
                account_id: "acct_1",
                forge: request.forge,
                base_url: request.base_url,
                username: null,
                display_name: "Acme",
                scopes: [],
                source: "bitbucket_access_token",
                created_at: "2026-01-01T00:00:00Z",
              },
            };
          default:
            return { type: "ack" };
        }
      }),
    },
  };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ ...mock.state, focus: "local", machines: {} }),
  getClient: () => mock.client,
  pushToast: mock.pushToast,
  // One computer, in front: Settings reaches it through the scope (ADR-159).
  clientFor: () => mock.client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({
    ...mock.state,
    connection: { status: "online" },
    daemonMachineId: null,
  }),
  getState: () => ({ ...mock.state, focus: "local", machines: {} }),
}));

import { ForgeSettings } from "./ForgeSettings";

await ensureNamespaces(["pullRequests", "settings"]);

/** Opens a ChipSelect's menu; Radix listens for the pointer down, not the click. */
function openChip(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(trigger);
}

beforeAll(() => {
  // Radix's dropdown expects these pointer-capture APIs, which jsdom lacks.
  Element.prototype.hasPointerCapture ??= () => false;
  Element.prototype.setPointerCapture ??= () => undefined;
  Element.prototype.releasePointerCapture ??= () => undefined;
});

afterEach(() => {
  cleanup();
  mock.requests.length = 0;
  mock.accounts = [];
  mock.offered = [];
  mock.client.request.mockClear();
  mock.pushToast.mockClear();
});

describe("Accounts while they are read", () => {
  const answer = mock.client.request.getMockImplementation() as (
    request: ClientRequest,
  ) => Promise<ResponseBody>;
  /** The account list alone answers like this, until the test ends. */
  const accountsAnswer = (reply: () => Promise<ResponseBody>) =>
    mock.client.request.mockImplementation((request) =>
      request.type === "forge_list_accounts" ? reply() : answer(request),
    );
  afterEach(() => {
    mock.client.request.mockImplementation(answer);
  });

  it("shows what stands under the table only once its length is known, and keeps it on refresh", async () => {
    render(<ForgeSettings />);
    expect(screen.queryByRole("button", { name: /Add account/ })).toBeNull();
    const add = await screen.findByRole("button", { name: /Add account/ });
    // A refresh that never answers changes nothing on the page.
    accountsAnswer(() => new Promise(() => undefined));
    const before = document.querySelector("table")?.outerHTML;
    fireEvent.click(screen.getByRole("button", { name: /^Refresh/ }));
    expect(document.querySelector("table")?.outerHTML).toBe(before);
    expect(add.isConnected).toBe(true);
  });

  it("offers the forms after a failed read too, with what went wrong", async () => {
    accountsAnswer(() => Promise.reject(new Error("the vault is locked")));
    render(<ForgeSettings />);
    expect(await screen.findByText("the vault is locked")).toBeTruthy();
    expect(screen.getByRole("button", { name: /Add account/ })).toBeTruthy();
  });
});

describe("Bitbucket token validation repository", () => {
  it("defaults to the first detected remote and can pick the second", async () => {
    render(<ForgeSettings />);

    expect(await screen.findByRole("combobox", { name: "Forge: GitHub" })).toBeTruthy();
    openChip(screen.getByRole("combobox", { name: "Forge: GitHub" }));
    fireEvent.click(await screen.findByRole("option", { name: /Bitbucket Cloud/ }));

    // The token help matches docs/forges.md.
    expect(screen.getByText(/Pull requests: read and write/)).toBeTruthy();

    // Two checkouts, so the form defaults to the first detected repository.
    const picker = await screen.findByRole("combobox", {
      name: "Bitbucket repository to validate against: alpha/widget",
    });
    openChip(picker);
    fireEvent.click(await screen.findByRole("option", { name: /beta\/gizmo/ }));
    await waitFor(() =>
      expect(
        screen.getByRole("combobox", {
          name: "Bitbucket repository to validate against: beta/gizmo",
        }),
      ).toBeTruthy(),
    );

    fireEvent.change(screen.getByLabelText("Forge token"), {
      target: { value: "ATBB-access" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Add account/ }));

    await waitFor(() => {
      const added = mock.requests.find((request) => request.type === "forge_add_account");
      expect(added).toBeDefined();
      expect(added).toMatchObject({
        type: "forge_add_account",
        forge: "bitbucket",
        repository: {
          forge: "bitbucket",
          owner: "beta",
          repo: "gizmo",
        },
      });
    });
  });
});

describe("forges a daemon lists", () => {
  async function options(): Promise<string[]> {
    openChip(await screen.findByRole("combobox", { name: "Forge: GitHub" }));
    return (await screen.findAllByRole("option")).map((option) => option.textContent ?? "");
  }

  it("offers the newer ones only where the daemon has them", async () => {
    render(<ForgeSettings />);
    // An older daemon lists none of them.
    const older = await options();
    expect(older).toHaveLength(6);
    expect(screen.queryByRole("button", { name: "Connect Origin CLI" })).toBeNull();
    cleanup();

    mock.offered = ["bitbucket_data_center", "gitcafe", "cursor_origin"];
    render(<ForgeSettings />);
    await screen.findByRole("button", { name: "Connect Origin CLI" });
    const names = (await options()).join(" ");
    expect(names).toContain("Bitbucket Data Center");
    expect(names).toContain("GitCafe");
    // Origin takes no token, and the beta is off.
    expect(names).not.toContain("Cursor Origin");
    expect(names).not.toContain("TanStack Source");
    expect(screen.queryByRole("button", { name: "Import from src" })).toBeNull();
  });

  it("adds a Data Center server at its own address", async () => {
    mock.offered = ["bitbucket_data_center"];
    render(<ForgeSettings />);
    await waitFor(() => expect(mock.client.request).toHaveBeenCalled());
    await options();
    fireEvent.click(await screen.findByRole("option", { name: /Bitbucket Data Center/ }));
    // It is not Bitbucket Cloud: no email, and no repository to prove it.
    expect(screen.queryByLabelText("Atlassian account email")).toBeNull();
    fireEvent.change(screen.getByLabelText("Forge base URL"), {
      target: { value: "https://acme.test/bitbucket/" },
    });
    fireEvent.change(screen.getByLabelText("Forge token"), { target: { value: "dc-token" } });
    fireEvent.click(screen.getByRole("button", { name: /Add account/ }));
    await waitFor(() =>
      expect(mock.requests.find((request) => request.type === "forge_add_account")).toMatchObject({
        forge: "bitbucket_data_center",
        base_url: "https://acme.test/bitbucket",
        username: null,
        repository: null,
      }),
    );
  });

  it("uses the selected GitCafe host for both CLI import and token setup", async () => {
    mock.offered = ["gitcafe"];
    render(<ForgeSettings />);
    const staging = "https://staging.git.cafe";
    openChip(await screen.findByRole("combobox", { name: "GitCafe host: https://git.cafe" }));
    fireEvent.click(await screen.findByRole("option", { name: staging }));
    fireEvent.click(screen.getByRole("button", { name: "Import from cafe" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain(staging);
    fireEvent.click(within(dialog).getByRole("button", { name: "Import token" }));
    await waitFor(() =>
      expect(mock.requests.find((request) => request.type === "forge_import_cli")).toMatchObject({
        forge: "gitcafe",
        base_url: staging,
      }),
    );
    await options();
    fireEvent.click(await screen.findByRole("option", { name: "GitCafe" }));
    expect(
      await screen.findByRole("combobox", { name: `Forge base URL: ${staging}` }),
    ).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Forge token"), { target: { value: "staging-only" } });
    fireEvent.click(screen.getByRole("button", { name: /Add account/ }));
    await waitFor(() =>
      expect(mock.requests.find((request) => request.type === "forge_add_account")).toMatchObject({
        forge: "gitcafe",
        base_url: staging,
      }),
    );
  });

  it("clears the token when switching GitCafe hosts", async () => {
    mock.offered = ["gitcafe"];
    render(<ForgeSettings />);
    await screen.findByRole("button", { name: "Import from cafe" });
    await options();
    fireEvent.click(await screen.findByRole("option", { name: "GitCafe" }));
    const token = screen.getByLabelText("Forge token") as HTMLInputElement;
    fireEvent.change(token, { target: { value: "production-only" } });
    openChip(screen.getByRole("combobox", { name: "Forge base URL: https://git.cafe" }));
    fireEvent.click(await screen.findByRole("option", { name: "https://staging.git.cafe" }));
    expect(token.value).toBe("");
  });

  it("connects the Origin CLI once, after saying what it does", async () => {
    mock.offered = ["cursor_origin"];
    render(<ForgeSettings />);
    fireEvent.click(await screen.findByRole("button", { name: "Connect Origin CLI" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("copies no token");
    expect(mock.requests.some((request) => request.type === "forge_import_cli")).toBe(false);
    fireEvent.click(within(dialog).getByRole("button", { name: "Connect Origin CLI" }));
    await waitFor(() =>
      expect(mock.requests.find((request) => request.type === "forge_import_cli")).toMatchObject({
        forge: "cursor_origin",
        base_url: null,
      }),
    );
    cleanup();

    mock.accounts = [
      {
        account_id: "acct_origin",
        forge: "cursor_origin",
        base_url: "https://cursor.com/codebase",
        username: "ada@acme.dev",
        display_name: null,
        scopes: [],
        source: "origin_cli",
        created_at: "2026-01-01T00:00:00Z",
      },
    ];
    render(<ForgeSettings />);
    await screen.findByText("ada@acme.dev");
    expect(screen.queryByRole("button", { name: "Connect Origin CLI" })).toBeNull();
  });
});
