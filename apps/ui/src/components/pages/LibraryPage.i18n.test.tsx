// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

import type { McpServerView, SkillInventory } from "@/gen";

const mock = vi.hoisted(() => ({
  app: {
    connection: { status: "online" },
    localHostId: "atlas" as string | null,
    hosts: { atlas: { name: "atlas", online: true } } as Record<string, unknown>,
    machines: {},
    ui: { layout: { librarySelected: "github" } },
  },
}));

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: unknown) => unknown) => selector(mock.app),
  getState: () => mock.app,
  frontMachine: () => "local",
  getClient: () => ({ onEvent: () => () => undefined, onReady: () => () => undefined }),
  onClientChange: () => () => undefined,
  pushToast: vi.fn(),
  setLibrarySelected: vi.fn(),
}));

import { McpApprovalCard } from "@/features/mcp/McpApprovalCard";
import { McpPage } from "@/features/mcp/McpPage";
import {
  applyMcpEvent,
  loadMcpServers,
  resetMcpStore,
  setMcpRequesterForTests,
  useMcp,
} from "@/features/mcp/store";
import { SkillsPage } from "@/features/skills/SkillsPage";
import {
  loadSkills,
  resetSkillsStore,
  setSkillsRequesterForTests,
  useSkills,
} from "@/features/skills/store";
import { clientProto, protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { LibraryErrorBanner } from "./LibraryErrorBanner";

await ensureNamespaces(["dialogs", "library", "settings"]);

const github: McpServerView = {
  id: "srv_1",
  name: "github",
  transport: {
    type: "stdio",
    command: "npx",
    args: ["-y", "@modelcontextprotocol/server-github"],
    cwd: null,
    env_keys: ["GITHUB_TOKEN"],
  },
  tags: [],
  enabled: { by_harness: [], by_machine: [] },
  status: "ready",
  tool_count: 12,
  last_error: null,
  runs_on: null,
  shared_to: [],
  imported_from: null,
  updated_at: "2026-11-13T10:00:00.000Z",
  apps_enabled: true,
};

const inventory: SkillInventory = {
  skills: [
    {
      id: "skl_1",
      name: "review",
      description: "Review a diff before it lands.",
      version: "abc123",
      source: { type: "harness_dir", harness: "codex" } as never,
      total_bytes: 4096,
      updated_at: "2026-11-13T10:00:00.000Z",
      installs: [
        {
          harness: "codex",
          installed: true,
          managed: true,
          enabled: true,
          version: "abc123",
          path: "/home/atlas/.codex/skills/review",
        },
      ],
      conflicts: 2,
    },
  ],
  harnesses: [
    {
      harness: "codex",
      detected: true,
      user_root: "/home/atlas/.codex/skills",
      project_root: ".codex/skills",
    },
  ],
} as never;

beforeAll(() => {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

beforeEach(() => {
  resetMcpStore();
  resetSkillsStore();
  mock.app.localHostId = "atlas";
});

afterEach(async () => {
  cleanup();
  setMcpRequesterForTests(null);
  setSkillsRequesterForTests(null);
  await act(() => setLocalePreference("en"));
});

function McpBanner() {
  const error = useMcp((state) => state.error);
  const action = useMcp((state) => state.errorAction);
  return <LibraryErrorBanner error={error} action={action} onRetry={() => undefined} />;
}

function SkillsBanner() {
  const error = useSkills((state) => state.error);
  const action = useSkills((state) => state.errorAction);
  return <LibraryErrorBanner error={error} action={action} onRetry={() => undefined} />;
}

describe("the library pages' error banner", () => {
  it("words the failed request where it is shown, and relabels on a language switch", async () => {
    setMcpRequesterForTests(() =>
      Promise.reject(new ReinRequestError(clientProto("unsupported", "noHost"))),
    );
    await loadMcpServers();

    render(<McpBanner />);
    expect(
      screen.getByText("The daemon has not reported its host yet. (list servers)"),
    ).toBeTruthy();

    await act(() => setLocalePreference("ja"));
    expect(
      screen.getByText("デーモンはまだホストを報告していません。（サーバーの一覧取得）"),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "再試行" })).toBeTruthy();
  });

  it("shows a daemon's own text as sent, with the request in the reader's language", async () => {
    await act(() => setLocalePreference("es"));
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.reject(new ReinRequestError(protoError("internal", "registry is locked", null)))
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();

    render(<SkillsBanner />);
    expect(screen.getByText("registry is locked (listar skills)")).toBeTruthy();
    expect(screen.getByText("El daemon no respondió.")).toBeTruthy();
  });
});

describe("the library pages in other languages", () => {
  it("renders the MCP page in Japanese, keeping names and commands as sent", async () => {
    setMcpRequesterForTests(() => Promise.resolve({ type: "mcp_servers", servers: [github] }));
    await loadMcpServers();
    await act(() => setLocalePreference("ja"));

    render(<McpPage />);
    const main = screen.getByRole("main", { name: "MCP サーバー" });
    const text = main.textContent ?? "";
    expect(text).toContain("github");
    expect(text).toContain("npx -y @modelcontextprotocol/server-github");
    expect(text).toContain("ツール 12 件");
    expect(text).toContain("環境変数 1 件 · 値は書き込み専用");
    expect(text).toContain("実行場所");
    expect(text).toContain("ホストの設定ファイル");
    expect(text).toContain("正常");
    expect(text).not.toMatch(/Where it runs|Credential|tools|Healthy|Host config file/);
    expect(
      screen.getByRole("switch", { name: "atlas の Claude Code で github をオフにする" }),
    ).toBeTruthy();
  });

  it("renders the compact Skills page in Japanese", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({ type: "skills", inventory })
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    await act(() => setLocalePreference("ja"));

    render(<SkillsPage />);
    const text = screen.getByRole("main", { name: "スキル" }).textContent ?? "";
    expect(text).toContain("1 件のスキル · Codex 用");
    expect(text).toContain("Codex で見つかりました");
    expect(text).toContain("Review a diff before it lands.");
    // One switch per skill, named in Japanese; no per-harness menu.
    expect(screen.getByRole("switch", { name: "このコンピューターでの review" })).toBeTruthy();
    // Managed mode is a Labs feature and the switch is off by default.
    expect(text).not.toContain("スキルフォルダーを rein で管理");
    expect(text).not.toMatch(/Installed skills|harnesses|Manage skill folders|conflicts|Sync now/);
  });

  it("offers managed skill folders only once the Labs switch is on", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({
            type: "skills",
            inventory: { ...(inventory as object), managed_labs: true } as never,
          })
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    await act(() => setLocalePreference("ja"));

    render(<SkillsPage />);
    const text = screen.getByRole("main", { name: "スキル" }).textContent ?? "";
    expect(text).toContain("スキルフォルダーを rein で管理");
  });

  it("tells a signed-in app that the computer's daemon is the one to sign in, in Spanish", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({
            type: "skills",
            inventory: {
              ...(inventory as object),
              sync: {
                state: "signed_out",
                last_sync: null,
                pushed: 0,
                pulled: 0,
                conflicts: 0,
                etag: null,
                message: "this computer is not signed in to rein-connect",
                hint: null,
              },
              managed: false,
              disabled: [],
            } as never,
          })
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    await act(() => setLocalePreference("es"));

    render(<SkillsPage />);
    const text =
      screen.getByRole("main", { name: "Skills" }).querySelector(".q-skill-sync")?.textContent ??
      "";
    expect(text).toContain("rein-connect");
    expect(text).toContain("reind login --connect");
    expect(text).not.toContain("not signed in");
    // Sync runs on its own: there is no button for it.
    expect(screen.queryByRole("button", { name: /Sincronizar/ })).toBeNull();
  });

  it("shows the offline banner, not the signed-out one, while the app is offline", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({
            type: "skills",
            inventory: {
              ...(inventory as object),
              sync: {
                state: "signed_out",
                last_sync: null,
                pushed: 0,
                pulled: 0,
                conflicts: 0,
                etag: null,
                message: null,
                hint: null,
              },
            } as never,
          })
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();
    mock.app.connection = { status: "offline" };
    try {
      render(<SkillsPage />);
      const text = screen.getByRole("main", { name: "Skills" }).textContent ?? "";
      expect(text).toContain("This app is offline.");
      expect(text).not.toContain("isn't signed in");
    } finally {
      mock.app.connection = { status: "online" };
    }
  });

  it("asks for a shared tool approval in Spanish", async () => {
    await act(() => setLocalePreference("es"));
    applyMcpEvent({
      type: "mcp_share_approval_requested",
      approval: {
        approval_id: "mcp-1",
        machine: "atlas",
        server: "github",
        tool: "write_file",
        arguments_preview: "",
        requested_at: "2026-11-14T10:00:00.000Z",
        expires_at: new Date(Date.now() + 5 * 60_000).toISOString(),
      },
    });

    render(<McpApprovalCard />);
    const card = screen.getByRole("region", { name: "Aprobación de herramienta compartida" });
    expect(card.textContent).toContain("atlas quiere ejecutar github__write_file");
    expect(card.textContent).toContain(
      "Servidor MCP compartido · la solicitud caduca dentro de 5 minutos",
    );
    expect(card.textContent).toContain("Sin argumentos");
    expect(screen.getByRole("button", { name: "Aprobar una vez" })).toBeTruthy();
  });
});

describe("the empty MCP page", () => {
  it("offers the servers the harnesses already have, next to adding one by hand", async () => {
    setMcpRequesterForTests((request) => {
      if (request.type === "list_servers")
        return Promise.resolve({ type: "mcp_servers", servers: [] });
      if (request.type !== "import") return Promise.reject(new Error(request.type));
      const found = request.harness === "codex" ? [] : [{ ...github, name: "figma" }];
      return Promise.resolve({
        type: "mcp_import_preview",
        preview: {
          harness: request.harness,
          origins: [],
          candidates: found.map((server) => ({
            name: server.name,
            transport: server.transport,
            origin: "~/.claude.json",
            existing: false,
          })),
          conflicts: [],
          selective: true,
        },
      });
    });
    await loadMcpServers();

    render(<McpPage />);
    expect(await screen.findByRole("button", { name: "Import 1 found server" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add server" })).toBeTruthy();
  });
});
