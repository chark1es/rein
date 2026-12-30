// @vitest-environment jsdom

import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MemoryPreview, MemoryRequest, MemoryTextAction, ResponseBody } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces, i18n, LOCALES } from "@/lib/i18n";

const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  onClientChange: () => () => {},
}));

import { setMemoryRequesterForTests } from "@/features/memory/store";
import { TryPrompt } from "./TryPrompt";

await ensureNamespaces(["instructions", "memory", "thread"]);

const reinClient = client as unknown as ReinClient;
let actions: MemoryTextAction[];
let answer: () => MemoryPreview | ReinRequestError;

function preview(overrides: Partial<MemoryPreview> = {}): MemoryPreview {
  return {
    skipped: null,
    project: "rein",
    slash_command: false,
    core: [],
    index: [],
    relevant: [],
    left_out: [],
    text: "",
    tokens: 0,
    ...overrides,
  };
}

beforeEach(() => {
  actions = [];
  answer = () => preview();
  setMemoryRequesterForTests(async (request: MemoryRequest): Promise<ResponseBody> => {
    if (request.type !== "text") throw new Error(`unexpected ${request.type}`);
    actions.push(request.action);
    const outcome = answer();
    if (outcome instanceof ReinRequestError) throw outcome;
    return { type: "memory_text", outcome: { kind: "preview", preview: outcome } };
  });
});

afterEach(() => {
  cleanup();
  setMemoryRequesterForTests(null);
});

function tryPrompt(text: string) {
  fireEvent.change(screen.getByRole("textbox", { name: "Prompt to try" }), {
    target: { value: text },
  });
  fireEvent.click(screen.getByRole("button", { name: "Try" }));
}

describe("Try a prompt", () => {
  it("asks for a project first and sends nothing", () => {
    render(<TryPrompt client={reinClient} workspacePath={null} computer="Workstation" />);
    expect(screen.getByText("Pick a project above to try a prompt in it.")).toBeTruthy();
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(actions).toEqual([]);
  });

  it("shows each tier's notes, why they were picked, and the text sent", async () => {
    answer = () =>
      preview({
        core: [
          {
            id: "mem_1",
            handle: "m7k2q9",
            title: "Prefers terse answers",
            scope: "global",
            tier: "core",
            tokens: 21,
            reasons: ["written by you", "scope: personal"],
            score: null,
          },
        ],
        relevant: [
          {
            id: "mem_2",
            handle: "m3fq2a",
            title: "Zebra deploys run on Fridays",
            scope: "project",
            tier: "relevant",
            tokens: 33,
            reasons: ["keyword: zebra, deploys", "scope: project"],
            score: 0.8125,
          },
        ],
        left_out: [
          {
            id: "mem_3",
            handle: "m9k1zz",
            title: "Zebra stripes are unique",
            scope: "project",
            tier: "relevant",
            tokens: 0,
            reasons: ["budget"],
            score: 0.41,
          },
        ],
        text: '<rein_memory tier="core">\n[core m7k2q9] Prefers terse answers\n</rein_memory>',
        tokens: 54,
      });
    render(<TryPrompt client={reinClient} workspacePath="/work/rein" computer="Workstation" />);
    tryPrompt("When do zebra deploys run");
    const out = await screen.findByRole("status");
    expect(actions).toEqual([
      {
        action: "preview",
        workspace_path: "/work/rein",
        project_id: null,
        prompt: "When do zebra deploys run",
      },
    ]);
    expect(out.textContent).toContain("2 notes would be added, about 54 tokens.");
    const core = within(out).getByRole("list", {
      name: "Core: pinned, written or accepted by you",
    });
    expect(core.textContent).toContain("m7k2q9");
    expect(core.textContent).toContain("Prefers terse answers");
    expect(core.textContent).toContain("Written by you");
    expect(core.textContent).toContain("About you");
    const matched = within(out).getByRole("list", { name: "Matched this prompt" });
    expect(matched.textContent).toContain("Keywords: zebra, deploys");
    expect(matched.textContent).toContain("score 0.813");
    const leftOut = within(out).getByRole("list", { name: "Matched, not sent" });
    expect(leftOut.textContent).toContain("Over the budget");
    fireEvent.click(within(out).getByRole("button", { name: "Show what is sent" }));
    expect(out.querySelector("pre")?.textContent).toContain("[core m7k2q9] Prefers terse answers");
  });

  it("says when nothing would be added", async () => {
    render(<TryPrompt client={reinClient} workspacePath="/work/rein" computer="Workstation" />);
    tryPrompt("hello");
    expect((await screen.findByRole("status")).textContent).toContain(
      "Nothing would be added for this prompt.",
    );
  });

  it("says why nothing goes: a project with memory off, or memory off on the computer", async () => {
    answer = () => preview({ skipped: "project_excluded" });
    render(<TryPrompt client={reinClient} workspacePath="/work/rein" computer="Workstation" />);
    tryPrompt("hello");
    expect((await screen.findByRole("status")).textContent).toContain(
      "Memory is off for rein, so nothing is added.",
    );
    answer = () =>
      new ReinRequestError({
        code: "unsupported",
        message: "Memory is off on this machine",
        hint: "Turn it on in Settings → Labs → Memory.",
      });
    tryPrompt("hello again");
    expect((await screen.findByRole("alert")).textContent).toBe(
      "Memory is off on Workstation, so nothing is added.",
    );
  });

  it("says a / command gets no matched notes", async () => {
    answer = () => preview({ slash_command: true });
    render(<TryPrompt client={reinClient} workspacePath="/work/rein" computer="Workstation" />);
    tryPrompt("/compact");
    await waitFor(() =>
      expect(screen.getByText("A / command gets no matched notes.")).toBeTruthy(),
    );
  });

  it("speaks every language rein ships", async () => {
    try {
      for (const locale of LOCALES) {
        await i18n.changeLanguage(locale);
        await ensureNamespaces(["instructions", "memory"]);
        const shown = render(
          <TryPrompt client={reinClient} workspacePath={null} computer="Workstation" />,
        );
        const title = i18n.t("instructions:tryPrompt.title");
        expect(title).not.toBe("tryPrompt.title");
        expect(screen.getByRole("heading", { name: title })).toBeTruthy();
        shown.unmount();
      }
    } finally {
      await i18n.changeLanguage("en");
    }
  });
});
