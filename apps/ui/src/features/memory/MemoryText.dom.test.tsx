// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  MemoryMarkdown,
  MemoryRequest,
  MemorySettingsView,
  MemoryTextAction,
  MemoryTextOutcome,
  ResponseBody,
} from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, i18n, LOCALES } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  onClientChange: () => () => {},
  navigate: vi.fn(),
  pushToast: vi.fn(),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ connection: { status: "online" }, ui: { route: { kind: "inbox" } }, machines: {} }),
}));

const toasts = vi.hoisted(() => ({ push: vi.fn() }));
vi.mock("@/lib/toast", () => ({ pushToast: toasts.push }));

/** This desktop's own daemon, as the shell proved it (or none). */
const own = vi.hoisted(() => ({ client: null as unknown }));
vi.mock("@/features/remote/ownDaemon", () => ({
  useOwnDaemon: () =>
    own.client
      ? { client: own.client, transport: "local", status: "online", hostName: null }
      : null,
}));

import { AutoMemoryQuestion } from "./AutoMemoryPrompt";
import { MarkdownEditor } from "./MarkdownEditor";
import { downloadMemoryZip, ImportMemoryDialog } from "./MemoryTransfer";
import { resetMemoryStoreForTests, setMemoryRequesterForTests } from "./store";

await ensureNamespaces(["memory", "common"]);
beforeAll(installPopupStubs);

const reinClient = client as unknown as ReinClient;

let requests: MemoryRequest[];
let answerText: (action: MemoryTextAction) => MemoryTextOutcome | Error;
let settings: MemorySettingsView;

function view(replace: boolean | null, enabled = true): MemorySettingsView {
  return {
    settings: {
      enabled,
      automatic_retrieval: true,
      core_budget_tokens: 800,
      relevant_budget_tokens: 1500,
      working_retention_days: 7,
      archive_unused_after_days: null,
      review_agent_project_memories: false,
      replace_claude_auto_memory: replace,
    },
    projects: [],
    hints: [],
    editable: true,
    can_write: true,
  };
}

const DOC: MemoryMarkdown = {
  scope: { kind: "global", id: "global", label: "" },
  text: [
    "# rein — memory about you",
    '<!-- rein memory · about you · Each "##" block is one note. Delete a block to archive it. -->',
    "",
    "## Prefers terse answers",
    "<!-- id=mem_1 rev=1 kind=preference -->",
    "",
    "## Uses tabs",
    "<!-- id=mem_2 rev=1 kind=preference -->",
    "",
  ].join("\n"),
  notes: 2,
  ids: ["mem_1", "mem_2"],
  revisions: [1, 1],
};

beforeEach(() => {
  requests = [];
  toasts.push.mockReset();
  own.client = null;
  settings = view(null);
  answerText = () => new Error("no answer");
  resetMemoryStoreForTests();
  setMemoryRequesterForTests(async (request): Promise<ResponseBody> => {
    requests.push(request);
    if (request.type === "get_settings") return { type: "memory_settings", settings };
    if (request.type === "set_settings") {
      settings = view(request.update.replace_claude_auto_memory ?? null);
      return { type: "memory_settings", settings };
    }
    if (request.type === "list") {
      return {
        type: "memory_page",
        page: { memories: [], next_cursor: null, suggested_count: 0, needs_review_count: 0 },
      };
    }
    if (request.type === "text") {
      const outcome = answerText(request.action);
      if (outcome instanceof Error) {
        throw new ReinRequestError({
          code: "invalid_request",
          message: outcome.message,
          hint: null,
        });
      }
      return { type: "memory_text", outcome };
    }
    throw new Error(`unexpected ${request.type}`);
  });
});

afterEach(() => {
  cleanup();
  setMemoryRequesterForTests(null);
  resetMemoryStoreForTests();
});

function textActions(): MemoryTextAction[] {
  return requests.flatMap((request) => (request.type === "text" ? [request.action] : []));
}

describe("Edit as Markdown", () => {
  it("marks the lines with problems and applies nothing", async () => {
    answerText = (action) =>
      action.action === "markdown_get"
        ? { kind: "markdown", doc: DOC }
        : {
            kind: "applied",
            result: {
              status: "rejected",
              errors: [
                {
                  line: 5,
                  code: "stale",
                  detail: "3",
                  message: "this note changed since you opened the text",
                },
                {
                  line: 8,
                  code: "bad_meta",
                  detail: "colour=blue",
                  message: "rein does not understand",
                },
              ],
            },
          };
    render(<MarkdownEditor open onClose={() => {}} />);
    const area = (await screen.findByRole("textbox", {
      name: "Memory as Markdown",
    })) as HTMLTextAreaElement;
    await waitFor(() => expect(area.value).toBe(DOC.text));
    fireEvent.change(area, { target: { value: DOC.text.replace("terse", "short") } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    const problems = await screen.findByRole("alert");
    expect(problems.textContent).toContain("2 problems. Nothing was changed.");
    expect(problems.textContent).toContain("it is at revision 3");
    expect(problems.textContent).toContain("“colour=blue”");
    const marked = [...document.querySelectorAll(".q-mtx-gutter .bad")].map(
      (line) => line.textContent,
    );
    expect(marked).toEqual(["5", "8"]);
    expect(area.getAttribute("aria-invalid")).toBe("true");
    const apply = textActions().find((action) => action.action === "markdown_apply");
    expect(apply).toMatchObject({
      action: "markdown_apply",
      scope: { kind: "global" },
      read_ids: ["mem_1", "mem_2"],
      read_revisions: [1, 1],
      confirm_archive: null,
    });
    // "Line 8" puts the caret on that line.
    fireEvent.click(within(problems).getByRole("button", { name: "Line 8" }));
    const before = DOC.text.split("\n").slice(0, 7).join("\n").length + 1;
    expect(area.selectionStart).toBe(before);
    expect(toasts.push).not.toHaveBeenCalled();
  });

  it("asks before archiving deleted blocks, then applies with the count", async () => {
    let applies = 0;
    answerText = (action) => {
      if (action.action === "markdown_get") return { kind: "markdown", doc: DOC };
      applies += 1;
      return applies === 1
        ? {
            kind: "applied",
            result: { status: "confirm", archive: 1, titles: ["Uses tabs"], token: "plan-1" },
          }
        : {
            kind: "applied",
            result: {
              status: "applied",
              updated: 0,
              created: 0,
              archived: 1,
              duplicates: 0,
              ids: ["mem_2"],
            },
          };
    };
    const onClose = vi.fn();
    render(<MarkdownEditor open onClose={onClose} />);
    const area = (await screen.findByRole("textbox", {
      name: "Memory as Markdown",
    })) as HTMLTextAreaElement;
    await waitFor(() => expect(area.value).toBe(DOC.text));
    fireEvent.change(area, {
      target: {
        value: DOC.text.replace("## Uses tabs\n<!-- id=mem_2 rev=1 kind=preference -->\n", ""),
      },
    });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    const question = await screen.findByRole("alert");
    expect(question.textContent).toContain("Archive 1 note?");
    expect(question.textContent).toContain("Uses tabs");
    fireEvent.click(within(question).getByRole("button", { name: "Archive it and apply" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    const applied = textActions().filter((action) => action.action === "markdown_apply");
    expect(
      applied.map((action) => action.action === "markdown_apply" && action.confirm_archive),
    ).toEqual([null, 1]);
    // The confirmation names the plan it was asked for, and the archive is
    // checked against the revisions the text was read at.
    expect(
      applied.map((action) => action.action === "markdown_apply" && action.confirm_token),
    ).toEqual([null, "plan-1"]);
    expect(applied[0]).toMatchObject({ read_revisions: [1, 1] });
    expect(toasts.push).toHaveBeenCalledWith({
      title: "Memory updated: 1 archived.",
      variant: "success",
    });
  });
});

describe("Import", () => {
  it("imports Claude Code's auto-memory as suggestions and says what was left out", async () => {
    answerText = (action) => {
      expect(action).toEqual({ action: "import", source: { kind: "claude_code" }, as_mine: false });
      return {
        kind: "imported",
        report: {
          imported: 3,
          as_mine: false,
          duplicates: 0,
          deleted: 0,
          secrets: 1,
          skipped: 0,
          ids: ["mem_a", "mem_b", "mem_c"],
        },
      };
    };
    const onImported = vi.fn();
    render(
      <ImportMemoryDialog
        open
        onClose={() => {}}
        client={reinClient}
        computer="Workstation"
        onImported={onImported}
      />,
    );
    expect(
      await screen.findByText("The notes Claude Code keeps for its projects on Workstation"),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Import" }));
    const status = await screen.findByRole("status");
    expect(status.textContent).toBe(
      "Imported 3 notes. They wait under Suggested. Left out: 1 that looks like a credential.",
    );
    expect(onImported).toHaveBeenCalledTimes(1);
  });

  it("imports as mine when asked and shows a refusal", async () => {
    answerText = () => new Error("rein could not find Claude Code's folder on this computer");
    render(<ImportMemoryDialog open onClose={() => {}} client={reinClient} computer="Laptop" />);
    fireEvent.click(await screen.findByRole("switch", { name: "Import as mine" }));
    fireEvent.click(screen.getByRole("button", { name: "Import" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "rein could not find Claude Code's folder",
    );
    expect(textActions()).toEqual([
      { action: "import", source: { kind: "claude_code" }, as_mine: true },
    ]);
  });
});

describe("Export", () => {
  it("downloads the zip the daemon made", async () => {
    answerText = () => ({
      kind: "export",
      file: { name: "rein-memory-2026-12-21.zip", data_base64: btoa("PK zip"), notes: 2 },
    });
    const created: Blob[] = [];
    const urls = {
      create: vi.fn((blob: Blob) => {
        created.push(blob);
        return "blob:zip";
      }),
      revoke: vi.fn(),
    };
    const originalCreate = URL.createObjectURL;
    const originalRevoke = URL.revokeObjectURL;
    URL.createObjectURL = urls.create;
    URL.revokeObjectURL = urls.revoke;
    const clicked: string[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      clicked.push(this.download);
    });
    try {
      await downloadMemoryZip(reinClient);
      expect(clicked).toEqual(["rein-memory-2026-12-21.zip"]);
      expect(created[0]?.type).toBe("application/zip");
      expect(created[0]?.size).toBe("PK zip".length);
    } finally {
      click.mockRestore();
      URL.createObjectURL = originalCreate;
      URL.revokeObjectURL = originalRevoke;
    }
  });
});

describe("the Claude auto-memory question", () => {
  it("is asked on this desktop's own daemon and Import and switch imports, then switches", async () => {
    own.client = reinClient;
    answerText = () => ({
      kind: "imported",
      report: {
        imported: 2,
        as_mine: false,
        duplicates: 0,
        deleted: 0,
        secrets: 0,
        skipped: 0,
        ids: ["mem_a", "mem_b"],
      },
    });
    render(<AutoMemoryQuestion />);
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Use rein memory instead of Claude's?");
    fireEvent.click(within(dialog).getByRole("button", { name: "Import and switch" }));
    await waitFor(() => expect(settings.settings.replace_claude_auto_memory).toBe(true));
    expect(textActions()).toEqual([
      { action: "import", source: { kind: "claude_code" }, as_mine: false },
    ]);
    const order = requests.map((request) => request.type);
    expect(order.indexOf("text")).toBeLessThan(order.lastIndexOf("set_settings"));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("Keep both turns the switch off and is not asked again", async () => {
    own.client = reinClient;
    const first = render(<AutoMemoryQuestion />);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Keep both" }));
    await waitFor(() => expect(settings.settings.replace_claude_auto_memory).toBe(false));
    expect(textActions()).toEqual([]);
    first.unmount();
    render(<AutoMemoryQuestion />);
    await act(async () => {
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(requests.filter((request) => request.type === "get_settings").length).toBe(2),
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("is never asked on a phone, the web or another computer", async () => {
    own.client = null;
    render(<AutoMemoryQuestion />);
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(requests).toEqual([]);
  });

  it("is not asked while memory is off", async () => {
    own.client = reinClient;
    settings = view(null, false);
    render(<AutoMemoryQuestion />);
    await waitFor(() => expect(requests.length).toBe(1));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("speaks every language rein ships", async () => {
    own.client = reinClient;
    try {
      for (const locale of LOCALES) {
        await i18n.changeLanguage(locale);
        await ensureNamespaces(["memory", "common"]);
        settings = view(null);
        const shown = render(<AutoMemoryQuestion />);
        const title = i18n.t("memory:autoMemory.title");
        expect(title).not.toBe("autoMemory.title");
        expect((await screen.findByRole("dialog")).textContent).toContain(title);
        expect(i18n.t("memory:text.errors.stale", { detail: "3" })).toContain("3");
        shown.unmount();
      }
    } finally {
      await i18n.changeLanguage("en");
    }
  });
});
