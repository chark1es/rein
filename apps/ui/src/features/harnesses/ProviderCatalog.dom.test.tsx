// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { AcpRegistryAgent, AcpRegistryPlan, ProviderCatalogEntry } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { matchingAgents } from "./AcpRegistryDialog";
import type { HarnessStore } from "./harnessStore";
import { freeAgentId, ProviderCatalog } from "./ProviderCatalog";

await ensureNamespaces(["settings", "common"]);

const provider = (fields: Partial<ProviderCatalogEntry>): ProviderCatalogEntry => ({
  id: "kiro",
  name: "Kiro",
  agent: {
    id: "kiro",
    name: "Kiro",
    command: "kiro-cli",
    args: ["acp"],
    env: {},
    working_dir: { kind: "thread_workspace" },
  },
  missing: [],
  configured: [],
  sign_in_command: "kiro-cli login",
  docs_url: "https://kiro.dev/docs/cli/acp/",
  modes: ["approval_required", "full_access"],
  limitations: [],
  ...fields,
});

const agent = (fields: Partial<AcpRegistryAgent>): AcpRegistryAgent => ({
  id: "goose",
  name: "goose",
  version: "1.64.0",
  description: "A local agent",
  authors: ["Block"],
  license: "Apache-2.0",
  kind: "binary",
  ...fields,
});

const plan: AcpRegistryPlan = {
  agent: agent({}),
  kind: "binary",
  source: "https://example.com/goose.tar.gz",
  commands: [],
  directory: "/data/acp-registry/goose/1.64.0-ab12cd34",
  program: "/data/acp-registry/goose/1.64.0-ab12cd34/goose",
  args: ["acp"],
  env: [],
  instance_id: "goose",
  confirmation: "plan-1",
};

/** A computer's store that answers each request type from `answers`. */
function storeWith(answers: Record<string, unknown>) {
  const request = vi.fn(async (body: { type: string }) => {
    const answer = answers[body.type];
    if (answer === undefined) throw new Error("unknown request");
    return answer;
  });
  const agents: unknown[] = [];
  const store = {
    useHarnesses: (select: (state: unknown) => unknown) => select({ agents }),
    agentsClient: () => ({ request }),
    addAcpAgent: vi.fn(() => Promise.resolve(null)),
    loadAcpAgents: vi.fn(() => Promise.resolve()),
  };
  return { store: store as unknown as HarnessStore, request, add: store.addAcpAgent };
}

const sent = (request: ReturnType<typeof storeWith>["request"]) =>
  request.mock.calls.map(([body]) => body.type);

afterEach(cleanup);

describe("the agents rein knows", () => {
  it("adds one that is installed with the daemon's own launch line", async () => {
    const entry = provider({ path: "/usr/bin/kiro-cli" });
    const { store, add } = storeWith({
      list_provider_catalog: { type: "provider_catalog", providers: [entry] },
    });
    render(<ProviderCatalog harnesses={store} />);
    fireEvent.click(await screen.findByRole("button", { name: "Add Kiro" }));
    await waitFor(() => expect(add).toHaveBeenCalledWith(entry.agent));
  });

  it("refreshes the SDK install and adds its dedicated driver", async () => {
    const script = "/data/provider-sdk/cursor-sdk/rein-sdk.mjs";
    const install = "npm install --prefix /data/provider-sdk/cursor-sdk @cursor/sdk@1.7.0";
    const sdk = provider({
      id: "cursor-sdk",
      name: "Cursor SDK",
      agent: {
        ...provider({}).agent,
        id: "cursor-sdk",
        name: "Cursor SDK",
        command: "node",
        args: [script],
      },
      path: "/bin/node",
      sign_in_command: "",
      install_command: install,
    });
    const catalog = {
      type: "provider_catalog",
      providers: [{ ...sdk, missing: ["@cursor/sdk@1.7.0"] }],
    };
    const { store, add } = storeWith({ list_provider_catalog: catalog });
    render(<ProviderCatalog harnesses={store} />);
    expect(await screen.findByText(install)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Add Cursor SDK" })).toBeNull();
    catalog.providers = [sdk];
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    fireEvent.click(await screen.findByRole("button", { name: "Add Cursor SDK" }));
    await waitFor(() => expect(add).toHaveBeenCalledWith(sdk.agent));
  });

  it("says what is missing and what the agent cannot do", async () => {
    const { store } = storeWith({
      list_provider_catalog: {
        type: "provider_catalog",
        providers: [
          provider({
            missing: ["kiro-cli"],
            install_command: "curl -fsSL https://cli.kiro.dev/install | bash",
            limitations: ["no_approvals"],
          }),
        ],
      },
    });
    render(<ProviderCatalog harnesses={store} />);
    expect(await screen.findByText("Needs kiro-cli on this computer")).toBeTruthy();
    expect(screen.getByText(/never asks before it edits files/)).toBeTruthy();
    expect(screen.getByText("curl -fsSL https://cli.kiro.dev/install | bash")).toBeTruthy();
    // Not in the registry, so rein has nothing to install it from.
    expect(screen.queryByRole("button", { name: /Review installing/ })).toBeNull();
    expect(screen.queryByRole("button", { name: "Add Kiro" })).toBeNull();
  });

  it("offers the registry when the path is absent, also as null", async () => {
    const sent = JSON.parse(
      JSON.stringify({
        ...provider({ missing: ["kiro-cli"], registry_id: "kiro" }),
        path: null,
        install_command: null,
      }),
    );
    const { store } = storeWith({
      list_provider_catalog: { type: "provider_catalog", providers: [sent] },
    });
    render(<ProviderCatalog harnesses={store} />);
    expect(await screen.findByRole("button", { name: /Review installing Kiro/ })).toBeTruthy();
  });

  it("shows the sign-in command as sent, and names PowerShell when it needs it", async () => {
    const plain = "/data/acp-registry/kiro/3.14.0-ab12cd34/kiro-cli login";
    const quoted = "& 'C:\\My Data\\acp-registry\\kiro\\3.14.0-ab12cd34\\kiro-cli.exe' login";
    const installed = { missing: ["kiro-cli"], configured: ["kiro"], registry_id: "kiro" };
    const { store } = storeWith({
      list_provider_catalog: {
        type: "provider_catalog",
        providers: [
          provider({ ...installed, sign_in_command: plain }),
          provider({ ...installed, id: "kiro-windows", sign_in_command: quoted }),
        ],
      },
    });
    render(<ProviderCatalog harnesses={store} />);
    expect((await screen.findByText(plain)).closest(".q-harness-manual")?.textContent).toContain(
      "Sign in from a terminal",
    );
    expect(screen.getByText(quoted).closest(".q-harness-manual")?.textContent).toContain(
      "Sign in from PowerShell",
    );
  });

  it("is left out on a daemon that does not know the request", async () => {
    const { store, request } = storeWith({});
    const { container } = render(<ProviderCatalog harnesses={store} />);
    await waitFor(() => expect(request).toHaveBeenCalled());
    expect(container.textContent).toBe("");
  });

  it("finds a free instance id", () => {
    expect(freeAgentId("kiro", [])).toBe("kiro");
    expect(freeAgentId("kiro", ["kiro", "kiro-2"])).toBe("kiro-3");
  });
});

describe("installing from the ACP registry", () => {
  const answers = {
    list_provider_catalog: { type: "provider_catalog", providers: [provider({})] },
    list_acp_registry: { type: "acp_registry", agents: [agent({})] },
    plan_acp_registry_install: { type: "acp_registry_plan", plan },
    install_acp_registry_agent: { type: "acp_agent", agent: {} },
  };

  it("shows the source and command, and installs only what was confirmed", async () => {
    const { store, request } = storeWith(answers);
    render(<ProviderCatalog harnesses={store} />);
    fireEvent.click(await screen.findByRole("button", { name: "Browse ACP registry" }));
    fireEvent.click(await screen.findByRole("button", { name: "Review installing goose" }));

    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByText(plan.source)).toBeTruthy();
    expect(within(dialog).getByText(plan.program)).toBeTruthy();
    expect(within(dialog).getByText(plan.directory)).toBeTruthy();
    // The registry gave no checksum, and that is said rather than left out.
    expect(within(dialog).getByText(/gives no checksum/)).toBeTruthy();
    // A first install has nothing of the person's to keep or replace.
    expect(within(dialog).queryByText(/arguments you edited/)).toBeNull();
    expect(within(dialog).queryByText("Keeps your variables")).toBeNull();
    expect(sent(request)).not.toContain("install_acp_registry_agent");

    fireEvent.click(within(dialog).getByRole("button", { name: "Install and add" }));
    await waitFor(() =>
      expect(request).toHaveBeenCalledWith(
        { type: "install_acp_registry_agent", confirmation: "plan-1" },
        expect.anything(),
      ),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("does not take an install sent with null for an update", async () => {
    const fresh = { ...agent({}), installed_as: null, installed_version: null };
    const { store } = storeWith({
      ...answers,
      list_acp_registry: { type: "acp_registry", agents: [fresh] },
      plan_acp_registry_install: { type: "acp_registry_plan", plan: { ...plan, agent: fresh } },
    });
    render(<ProviderCatalog harnesses={store} />);
    fireEvent.click(await screen.findByRole("button", { name: "Browse ACP registry" }));
    fireEvent.click(await screen.findByRole("button", { name: "Review installing goose" }));
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByRole("button", { name: "Install and add" })).toBeTruthy();
    expect(within(dialog).queryByText(/arguments you edited/)).toBeNull();
  });

  it("names the variables an update keeps and says edited arguments are replaced", async () => {
    const updated = {
      ...plan,
      agent: agent({ installed_as: "work", installed_version: "1.0.0" }),
      env: ["API_KEY", "MODE=a=b"],
    };
    const { store } = storeWith({
      ...answers,
      plan_acp_registry_install: { type: "acp_registry_plan", plan: updated },
    });
    render(<ProviderCatalog harnesses={store} />);
    fireEvent.click(await screen.findByRole("button", { name: "Browse ACP registry" }));
    fireEvent.click(await screen.findByRole("button", { name: "Review installing goose" }));

    const dialog = await screen.findByRole("dialog");
    const kept = (await within(dialog).findByText("Keeps your variables")).parentElement;
    const set = within(dialog).getByText("With variables").parentElement;
    expect(kept?.textContent).toContain("API_KEY");
    expect(kept?.textContent).not.toContain("MODE");
    expect(set?.textContent).toContain("MODE=a=b");
    expect(set?.textContent).not.toContain("API_KEY");
    expect(within(dialog).getByText(/arguments you edited/)).toBeTruthy();
  });

  it("asks for a new look after a failed install", async () => {
    const { store } = storeWith({ ...answers, install_acp_registry_agent: undefined });
    render(<ProviderCatalog harnesses={store} />);
    fireEvent.click(await screen.findByRole("button", { name: "Browse ACP registry" }));
    fireEvent.click(await screen.findByRole("button", { name: "Review installing goose" }));
    fireEvent.click(await screen.findByRole("button", { name: "Install and add" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(
      (screen.getByRole("button", { name: "Install and add" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("matches every word against the name, id, publisher and description", () => {
    const agents = [agent({}), agent({ id: "kiro", name: "Kiro CLI", authors: ["Amazon"] })];
    expect(matchingAgents(agents, " amazon kiro ").map((entry) => entry.id)).toEqual(["kiro"]);
    expect(matchingAgents(agents, "")).toHaveLength(2);
  });
});
