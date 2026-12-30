// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  EffectiveInstructions,
  InstructionLayer,
  InstructionPutOutcome,
  InstructionsRequest,
  ResponseBody,
  ThreadSummary,
} from "@/gen";
import { ensureNamespaces, i18n, LOCALES } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

const navigate = vi.fn();
const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  navigate: (route: unknown) => navigate(route),
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({ connection: { status: "online" }, ui: { route: { kind: "inbox" } }, machines: {} }),
}));

import type { SettingsComputer } from "@/features/settingsScope/ScopedPage";
import type { ReinClient } from "@/lib/client/client";
import { EffectivePrompt } from "./InstructionsSettings";
import { LayerEditor } from "./LayerEditor";
import { setExternalEditorForTests, setInstructionsRequesterForTests } from "./store";
import { ThreadInstructions } from "./ThreadInstructions";

await ensureNamespaces(["instructions", "thread"]);
beforeAll(installPopupStubs);

const reinClient = client as unknown as ReinClient;

function layer(body: string, revision: number, inherit = true): InstructionLayer {
  return {
    project: null,
    body,
    inherit_global: inherit,
    revision,
    updated_at: revision ? "2026-12-19T10:00:00Z" : null,
  };
}

let requests: InstructionsRequest[];
let stored: InstructionLayer;
let nextPut: ((request: InstructionsRequest) => InstructionPutOutcome) | null;
let effective: EffectiveInstructions;

function answer(request: InstructionsRequest): ResponseBody {
  requests.push(request);
  switch (request.type) {
    case "get":
      return { type: "instruction_layer", layer: stored };
    case "put": {
      if (nextPut) return { type: "instruction_put", outcome: nextPut(request) };
      stored = layer(request.body.trim(), stored.revision + 1);
      return { type: "instruction_put", outcome: { outcome: "saved", layer: stored } };
    }
    case "history":
      return {
        type: "instruction_history",
        revisions: [
          {
            revision: 2,
            body: "Answer briefly.",
            inherit_global: true,
            at: "2026-12-19T10:00:00Z",
          },
          { revision: 1, body: "Use npm.", inherit_global: true, at: "2026-12-18T10:00:00Z" },
        ],
      };
    case "effective":
      return { type: "instructions_effective", view: effective };
  }
}

function effectiveView(overrides: Partial<EffectiveInstructions> = {}): EffectiveInstructions {
  return {
    harness: "claude_code",
    project: { project_id: "git:abc", name: "rein" },
    fp: "f00d",
    blocks: [
      {
        source: "global",
        state: "included",
        text: '<rein_instructions scope="global">\nAnswer briefly.\n</rein_instructions>',
        bytes: 70,
        tokens: 18,
      },
      { source: "project", state: "not_inherited", text: "", bytes: 0, tokens: 0 },
      {
        source: "core",
        state: "included",
        text: "<rein_core>\nrules\n</rein_core>",
        bytes: 30,
        tokens: 8,
      },
    ],
    text: "",
    channel: "system_prompt",
    harness_files: ["/work/rein/CLAUDE.md"],
    thread: null,
    ...overrides,
  };
}

beforeEach(() => {
  requests = [];
  stored = layer("Answer briefly.", 2);
  nextPut = null;
  effective = effectiveView();
  setInstructionsRequesterForTests(async (request) => answer(request));
  setExternalEditorForTests(null);
});

afterEach(() => {
  cleanup();
  setInstructionsRequesterForTests(null);
  setExternalEditorForTests(undefined);
  navigate.mockReset();
});

function editor() {
  return render(
    <LayerEditor
      client={reinClient}
      layer={{ kind: "global" }}
      project={false}
      label="All projects"
      placeholder="For example"
      editable
    />,
  );
}

async function textbox(): Promise<HTMLTextAreaElement> {
  const box = (await screen.findByRole("textbox", { name: "All projects" })) as HTMLTextAreaElement;
  await waitFor(() => expect(box.value).toBe(stored.body));
  return box;
}

describe("the layer editor", () => {
  it("saves with the revision it read and counts bytes against the limit", async () => {
    editor();
    const box = await textbox();
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    expect(screen.getByText("15 of 8,192 bytes")).toBeTruthy();
    fireEvent.change(box, { target: { value: "Answer briefly. Use pnpm." } });
    expect(save.disabled).toBe(false);
    await act(async () => fireEvent.click(save));
    await waitFor(() => expect(stored.revision).toBe(3));
    expect(requests.find((request) => request.type === "put")).toEqual({
      type: "put",
      layer: { kind: "global" },
      body: "Answer briefly. Use pnpm.",
      inherit_global: null,
      base_revision: 2,
    });
  });

  // Council A A10: a folder's editor saves to the project it read, not to
  // whatever the folder resolves to when Save is pressed.
  it("saves a folder's layer to the project it read", async () => {
    stored = { ...layer("Use pnpm.", 2), project: { project_id: "git:abc", name: "rein" } };
    render(
      <LayerEditor
        client={reinClient}
        layer={{ kind: "workspace", workspace_path: "/work/rein" }}
        project
        label="This project"
        placeholder="For example"
        editable
      />,
    );
    const box = (await screen.findByRole("textbox", {
      name: "This project",
    })) as HTMLTextAreaElement;
    await waitFor(() => expect(box.value).toBe("Use pnpm."));
    fireEvent.change(box, { target: { value: "Use pnpm. Run the tests." } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    await waitFor(() =>
      expect(requests.find((request) => request.type === "put")).toMatchObject({
        layer: { kind: "project", project_id: "git:abc" },
        body: "Use pnpm. Run the tests.",
        base_revision: 2,
      }),
    );
  });

  it("refuses to save text over the limit before asking the daemon", async () => {
    editor();
    const box = await textbox();
    fireEvent.change(box, { target: { value: "é".repeat(4_200) } });
    expect(screen.getByText("Too long. Shorten it to 8,192 bytes.")).toBeTruthy();
    expect((screen.getByRole("button", { name: "Save" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("keeps the person's text when another device saved first", async () => {
    nextPut = () => ({ outcome: "stale", current: layer("Saved elsewhere.", 5) });
    editor();
    const box = await textbox();
    fireEvent.change(box, { target: { value: "Mine." } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    expect(await screen.findByText("Changed somewhere else")).toBeTruthy();
    expect(box.value).toBe("Mine.");
    // Saving over it names the revision the daemon reported.
    nextPut = null;
    stored = layer("Saved elsewhere.", 5);
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Save mine instead" })),
    );
    const puts = requests.filter((request) => request.type === "put");
    expect(puts.at(-1)).toMatchObject({ body: "Mine.", base_revision: 5 });
    await waitFor(() => expect(screen.queryByText("Changed somewhere else")).toBeNull());
  });

  it("loads the saved version on request", async () => {
    nextPut = () => ({ outcome: "stale", current: layer("Saved elsewhere.", 5) });
    editor();
    const box = await textbox();
    fireEvent.change(box, { target: { value: "Mine." } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    fireEvent.click(await screen.findByRole("button", { name: "Load the saved version" }));
    expect(box.value).toBe("Saved elsewhere.");
  });

  it("names a refused secret by its kind, never its value", async () => {
    nextPut = () => ({ outcome: "refused", refusal: { reason: "secret", kind: "api_key" } });
    editor();
    const box = await textbox();
    fireEvent.change(box, { target: { value: "Deploy with the key." } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    expect(
      await screen.findByText(
        "This looks like it contains an API key or access token. rein doesn't send credentials to agents, so remove it and save again.",
      ),
    ).toBeTruthy();
  });

  it("puts an earlier version from history into the editor without saving it", async () => {
    editor();
    const box = await textbox();
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "History" })));
    const uses = await screen.findAllByRole("button", { name: "Use this version" });
    fireEvent.click(uses[1] as HTMLElement);
    expect(box.value).toBe("Use npm.");
    expect(requests.some((request) => request.type === "put")).toBe(false);
  });

  it("opens the text in the desktop editor and applies what was saved there", async () => {
    const files = new Map<string, string>();
    setExternalEditorForTests({
      open: async (text) => {
        files.set("/tmp/rein-instructions/instructions-1.md", text);
        return "/tmp/rein-instructions/instructions-1.md";
      },
      read: async (path) => `${files.get(path) ?? ""}\nEdited outside.`,
      close: async (path) => {
        files.delete(path);
      },
    });
    editor();
    const box = await textbox();
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Open in my editor" })),
    );
    await act(async () => fireEvent.click(await screen.findByRole("button", { name: "Apply" })));
    expect(box.value).toBe("Answer briefly.\nEdited outside.");
    fireEvent.click(screen.getByRole("button", { name: "Stop editing" }));
    expect(files.size).toBe(0);
  });

  it("removes the editor's private copy after a save and when the page goes", async () => {
    const closed: string[] = [];
    let opened = 0;
    setExternalEditorForTests({
      open: async () => `/cache/rein/instructions-edit/instructions-${++opened}.md`,
      read: async () => "From the editor.",
      close: async (path) => {
        closed.push(path);
      },
    });
    const view = editor();
    await textbox();
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Open in my editor" })),
    );
    await act(async () => fireEvent.click(await screen.findByRole("button", { name: "Apply" })));
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Save" })));
    await waitFor(() =>
      expect(closed).toEqual(["/cache/rein/instructions-edit/instructions-1.md"]),
    );
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Open in my editor" })),
    );
    await screen.findByRole("button", { name: "Apply" });
    view.unmount();
    await waitFor(() => expect(closed).toHaveLength(2));
  });

  it("speaks every language rein ships", async () => {
    try {
      for (const locale of LOCALES) {
        await i18n.changeLanguage(locale);
        await ensureNamespaces(["instructions"]);
        const view = editor();
        await textbox();
        const save = i18n.t("instructions:editor.save");
        expect(screen.getByRole("button", { name: save })).toBeTruthy();
        expect(save).not.toBe("editor.save");
        view.unmount();
      }
    } finally {
      await i18n.changeLanguage("en");
    }
  });
});

describe("the effective prompt", () => {
  it("lists the harness base, its files and each block with its state, size and channel", async () => {
    const part = {
      computer: { key: "local", name: "Workstation", seed: "local", online: true, front: true },
      client: reinClient,
      slice: () => undefined,
    } as unknown as SettingsComputer;
    render(<EffectivePrompt part={part} />);
    expect(await screen.findByText("Claude Code base prompt")).toBeTruthy();
    expect(screen.getByText("Managed by Claude Code")).toBeTruthy();
    expect(screen.getByText("/work/rein/CLAUDE.md")).toBeTruthy();
    expect(screen.getByText("Your instructions: all projects")).toBeTruthy();
    expect(screen.getByText("Turned off for this project")).toBeTruthy();
    expect(screen.getByText("rein rules (locked)")).toBeTruthy();
    expect(screen.getAllByText(/Appended to Claude Code's system prompt/).length).toBe(2);
    expect(screen.getByText(/70 bytes · about 18 tokens/)).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Show text" })[0] as HTMLElement);
    expect(screen.getByText(/Answer briefly\./)).toBeTruthy();
    expect(requests.at(-1)).toMatchObject({ type: "effective", harness: "claude_code" });
  });
  it("says rein core is not sent to a channel-less harness with nothing to add", async () => {
    effective = effectiveView({
      harness: "codex",
      channel: "first_message",
      harness_files: [],
      blocks: [
        { source: "global", state: "empty", text: "", bytes: 0, tokens: 0 },
        { source: "core", state: "not_sent", text: "<rein_core/>", bytes: 12, tokens: 3 },
      ],
    });
    const part = {
      computer: { key: "local", name: "Workstation", seed: "local", online: true, front: true },
      client: reinClient,
      slice: () => undefined,
    } as unknown as SettingsComputer;
    render(<EffectivePrompt part={part} />);
    expect(await screen.findByText("Not sent")).toBeTruthy();
    expect(
      screen.getByText(/rein's display guidance reaches it through rein's tools/),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Show text" })).toBeNull();
  });
});

describe("the thread's instructions chip", () => {
  const summary = {
    thread_id: "thr_a",
    harness: "codex",
    last_activity: "2026-12-19T10:00:00Z",
  } as unknown as ThreadSummary;

  it("says an update goes with the next message and shows what was sent", async () => {
    effective = effectiveView({
      thread: { status: "update_pending", sent_fp: "abc", sent_text: "<rein_core>old</rein_core>" },
    });
    render(<ThreadInstructions summary={summary} />);
    const chip = await screen.findByRole("button", { name: "Update goes with your next message" });
    await act(async () => fireEvent.click(chip));
    fireEvent.click(await screen.findByRole("button", { name: "View instructions sent" }));
    expect(screen.getByText("<rein_core>old</rein_core>")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Edit instructions" }));
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/instructions",
    });
    expect(requests.at(-1)).toMatchObject({
      type: "effective",
      thread_id: "thr_a",
      harness: "codex",
    });
  });

  it("is quiet for a thread with no instructions in force and nothing pending", async () => {
    effective = effectiveView({
      blocks: [
        { source: "global", state: "empty", text: "", bytes: 0, tokens: 0 },
        { source: "core", state: "included", text: "<rein_core/>", bytes: 12, tokens: 3 },
      ],
      thread: { status: "current", sent_fp: "abc", sent_text: null },
    });
    const view = render(<ThreadInstructions summary={summary} />);
    await waitFor(() => expect(requests.length).toBe(1));
    expect(view.container.textContent).toBe("");
  });

  it("shows current instructions as current", async () => {
    effective = effectiveView({ thread: { status: "current", sent_fp: "abc", sent_text: null } });
    render(<ThreadInstructions summary={summary} />);
    expect(await screen.findByRole("button", { name: "Instructions current" })).toBeTruthy();
  });
});
