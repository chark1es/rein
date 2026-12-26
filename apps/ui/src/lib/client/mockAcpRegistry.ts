import type {
  AcpAgent,
  AcpAgentSpec,
  AcpRegistryAgent,
  AcpRegistryPlan,
  ProviderCatalogEntry,
} from "@/gen";

/**
 * The demo daemon's agents rein knows by name, and a few entries of the public
 * ACP registry. Installing one here only adds a row: nothing is downloaded.
 */

const agentOf = (
  id: string,
  name: string,
  command: string,
  args: string[],
  env: Record<string, string> = {},
): AcpAgentSpec => ({
  id,
  name,
  command,
  args,
  env,
  working_dir: { kind: "thread_workspace" },
});

const PROVIDERS: Omit<ProviderCatalogEntry, "configured">[] = [
  {
    id: "copilot",
    name: "GitHub Copilot",
    agent: agentOf("copilot", "GitHub Copilot", "copilot", ["--acp"]),
    path: "/usr/local/bin/copilot",
    missing: [],
    registry_id: "github-copilot-cli",
    install_command: "npm install -g @github/copilot",
    sign_in_command: "copilot login",
    docs_url: "https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server",
    modes: ["approval_required", "full_access"],
    limitations: ["preview_protocol"],
  },
  {
    id: "kiro",
    name: "Kiro",
    agent: agentOf("kiro", "Kiro", "kiro-cli", ["acp", "--agent-engine=v3", "--auth-method=cli"]),
    missing: ["kiro-cli"],
    registry_id: "kiro",
    install_command: "curl -fsSL https://cli.kiro.dev/install | bash",
    sign_in_command: "kiro-cli login",
    docs_url: "https://kiro.dev/docs/cli/acp/",
    modes: ["approval_required", "full_access"],
    limitations: ["personas_chosen_in_agent"],
  },
  {
    id: "fx",
    name: "fx",
    agent: agentOf("fx", "fx", "fx", ["acp"]),
    missing: ["fx"],
    install_command: "curl -fsSL https://fx.sh/setup.sh | bash",
    sign_in_command: "fx login",
    docs_url: "https://fx.sh/docs/using-fx/acp",
    modes: ["approval_required", "full_access"],
    limitations: ["permission_at_start", "no_windows"],
  },
];

const REGISTRY: AcpRegistryAgent[] = [
  {
    id: "goose",
    name: "goose",
    version: "1.64.0",
    description: "A local, extensible, open source AI agent",
    authors: ["Block"],
    license: "Apache-2.0",
    url: "https://block.github.io/goose/",
    kind: "binary",
  },
  {
    id: "kiro",
    name: "Kiro CLI",
    version: "3.14.0",
    description: "The Kiro coding agent",
    authors: ["Amazon"],
    license: "proprietary",
    url: "https://kiro.dev/docs/cli/acp/",
    kind: "binary",
  },
  {
    id: "qwen-code",
    name: "Qwen Code",
    version: "0.31.1",
    description: "Alibaba's Qwen coding assistant",
    authors: ["Alibaba Qwen Team"],
    license: "Apache-2.0",
    url: "https://qwenlm.github.io/qwen-code-docs/",
    kind: "npm",
  },
];

const ROOT = "/home/you/.local/share/rein/acp-registry";

/** The providers, with which configured agents run each. */
export function mockProviderCatalog(agents: AcpAgent[]): ProviderCatalogEntry[] {
  return PROVIDERS.map((provider) => {
    const running = agents.filter(
      (agent) =>
        agent.command === provider.agent.command ||
        (agent.registry_id && agent.registry_id === provider.registry_id),
    );
    // Like the daemon, signs in with the program a thread starts. The sample
    // install paths are plain, so nothing here needs quoting.
    const program = running[0]?.command ?? provider.agent.command;
    return {
      ...provider,
      configured: running.map((agent) => agent.id),
      sign_in_command: program + provider.sign_in_command.slice(provider.agent.command.length),
    };
  });
}

/** The registry, with what is already installed from it. */
export function mockRegistryAgents(agents: AcpAgent[]): AcpRegistryAgent[] {
  return REGISTRY.map((entry) => {
    const installed = agents.find((agent) => agent.registry_id === entry.id);
    return installed
      ? { ...entry, installed_as: installed.id, installed_version: entry.version }
      : entry;
  });
}

/** What installing one entry would do. Its confirmation is its registry id. */
export function mockRegistryPlan(registryId: string, agents: AcpAgent[]): AcpRegistryPlan | null {
  const agent = mockRegistryAgents(agents).find((entry) => entry.id === registryId);
  if (!agent?.kind) return null;
  const directory = `${ROOT}/${agent.id}/${agent.version}-ab12cd34`;
  const known = PROVIDERS.find((provider) => provider.registry_id === registryId);
  const installed = agents.find((entry) => entry.id === agent.installed_as);
  const common = {
    agent,
    kind: agent.kind,
    directory,
    args: known?.agent.args ?? ["acp"],
    // The sample entries set no variables; an update names the saved ones.
    env: Object.keys(installed?.env ?? {}),
    instance_id: agent.installed_as ?? known?.id ?? agent.id,
    confirmation: agent.id,
  };
  if (agent.kind === "npm") {
    const source = `@qwen-code/qwen-code@${agent.version}`;
    return {
      ...common,
      source,
      commands: [`npm install --prefix ${directory} --no-audit --no-fund ${source}`],
      program: "@qwen-code/qwen-code",
    };
  }
  return {
    ...common,
    source: `https://example.com/${agent.id}-${agent.version}.tar.gz`,
    sha256: "bd4b2664823f832994701aca7658d58ba6fd438c35f1146b6e34f5feed424852",
    commands: [],
    program: `${directory}/${agent.id}`,
  };
}
