// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MemoryPatch, MemoryRequest, ResponseBody, ToolCall } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { MockMemory } from "@/lib/client/mockMemory";
import { ensureNamespaces } from "@/lib/i18n";
import { SETTINGS_ROUTE } from "@/lib/router";

const navigate = vi.fn();

const client = vi.hoisted(() => ({
  request: () => Promise.reject(new Error("unexpected request")),
  onEvent: () => () => {},
  onReady: () => () => {},
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => client,
  getState: () => ({ connection: { status: "online" }, focus: "local", machines: {} }),
  // One computer, in front: Settings reaches it through the scope (ADR-159).
  clientFor: () => client,
  connectedMachines: () => ["local"],
  sliceFor: () => ({ connection: { status: "online" }, daemonMachineId: null }),
  onClientChange: () => () => {},
  pushToast: vi.fn(),
  navigate: (route: unknown) => navigate(route),
  useApp: (selector: (state: unknown) => unknown) =>
    selector({
      connection: { status: "online" },
      ui: { route: { kind: "inbox" } },
      focus: "local",
      machines: {},
    }),
}));

const screenSize = vi.hoisted(() => ({ phone: false }));
vi.mock("@/hooks/use-media-query", () => ({ useIsPhone: () => screenSize.phone }));
// Not this desktop's own daemon: the Claude auto-memory question stays away.
vi.mock("@/features/remote/ownDaemon", () => ({ useOwnDaemon: () => null }));

import { resetScopedResourcesForTests } from "@/features/settingsScope/resource";
import { saveMemorySettings } from "./changes";
import { MemoryPage } from "./MemoryPage";
import { type MemorySave, MemorySavedRow, memorySave } from "./MemorySavedRow";
import { MemoryLabsGroup, MemorySettingsForm } from "./MemorySettings";
import {
  applyMemoryEvent,
  getMemoryState,
  loadMemorySettings,
  resetMemoryStoreForTests,
  setMemoryRequesterForTests,
} from "./store";
import { ThreadMemoryPanel } from "./ThreadMemory";

await ensureNamespaces(["memory", "sidebar", "thread"]);

let backend: MockMemory;
let requests: MemoryRequest[];

/** The mock daemon's memory behind the store, so tests exercise real replies. */
function useBackend(): void {
  backend = new MockMemory();
  requests = [];
  setMemoryRequesterForTests(
    (request) =>
      new Promise<ResponseBody>((resolve, reject) => {
        requests.push(request);
        backend.handle(request, {
          ok: resolve,
          err: (code, message, hint) => reject(new ReinRequestError({ code, message, hint })),
          transient: (event) => queueMicrotask(() => applyMemoryEvent(event)),
          threadTitle: (id) => (id.startsWith("thr_") ? "A thread" : null),
        });
      }),
  );
}

async function turnOn(): Promise<void> {
  await act(async () => {
    await saveMemorySettings({ enabled: true });
  });
}

beforeEach(() => {
  screenSize.phone = false;
  resetMemoryStoreForTests();
  resetScopedResourcesForTests();
  navigate.mockReset();
  useBackend();
});

afterEach(() => {
  cleanup();
  setMemoryRequesterForTests(null);
  resetMemoryStoreForTests();
});

describe("the Memory page", () => {
  it("says memory is in Labs while it is off and offers the way there", async () => {
    render(<MemoryPage path="/memory" />);
    expect(await screen.findByText("Memory is in Labs")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Open Labs" }));
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/labs",
    });
  });

  it("hides itself on a daemon without memory", async () => {
    setMemoryRequesterForTests(() =>
      Promise.reject(new ReinRequestError(clientProto("unsupported", "memoryUnsupported"))),
    );
    render(<MemoryPage path="/memory" />);
    expect(await screen.findByText("This daemon has no memory")).toBeTruthy();
    expect(getMemoryState().supported).toBe(false);
  });

  it("lists memories pinned first, with scope, kind and source on line two", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "In use" });
    const rows = within(list).getAllByRole("button");
    expect(rows[0]?.textContent).toContain("Prefers short answers with the command first");
    expect(rows[0]?.textContent).toContain("About you");
    expect(rows[0]?.textContent).toContain("Preference");
    expect(
      within(list).getByText("Auth tests are flaky when the fixture clock is real"),
    ).toBeTruthy();
    expect(list.textContent).toContain("Claude Code");
    // Suggestions wait for the person: the one blue line on the page.
    expect(screen.getByText(/wait for you/)).toBeTruthy();
  });

  it("switches views and shows suggestions with who proposed them", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("radio", { name: /Suggested/ }));
    const list = await screen.findByRole("list", { name: "Suggested" });
    expect(list.textContent).toContain("Suggested by Claude Code");
    expect(list.textContent).toContain("Codex proposes a change");
  });

  it("searches as the person types and says when nothing matches", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.change(screen.getByRole("searchbox", { name: "Search memory" }), {
      target: { value: "zzzz-nothing" },
    });
    expect(await screen.findByText("No memories match “zzzz-nothing”.")).toBeTruthy();
    expect(requests.some((request) => request.type === "search")).toBe(true);
  });

  it("opens a row's detail from the keyboard", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "In use" });
    const row = within(list).getAllByRole("button")[0] as HTMLButtonElement;
    row.focus();
    expect(document.activeElement).toBe(row);
    fireEvent.click(row);
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "memory",
      path: "/memory/mem_01",
    });
  });

  it("writes a new memory and refuses a credential by kind", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getAllByRole("button", { name: "New memory" })[0] as HTMLElement);
    const dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText(/Title/), {
      target: { value: "Deploy" },
    });
    const secret = `ghp_${"aB3dE5fG7hJ9kL2mN4pQ6r"}`;
    fireEvent.change(within(dialog).getByLabelText(/Note/), {
      target: { value: `token ${secret}` },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Save memory" }));
    const alert = await within(dialog).findByRole("alert");
    expect(alert.textContent).toContain("API key");
    expect(alert.textContent).not.toContain(secret);

    fireEvent.change(within(dialog).getByLabelText(/Note/), {
      target: { value: "Deploys go out on Tuesdays" },
    });
    fireEvent.click(within(dialog).getByRole("button", { name: "Save memory" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText("Deploy")).toBeTruthy();
  });
});

describe("the Memory page on a phone", () => {
  beforeEach(() => {
    screenSize.phone = true;
  });

  it("is pushed from Settings → Memory and goes back there", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("button", { name: "Memory settings" }));
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "settings",
      path: "/settings/memory",
    });
  });

  it("goes back to Settings while it is unknown whether this computer has memory", async () => {
    setMemoryRequesterForTests(() => new Promise<ResponseBody>(() => {}));
    render(<MemoryPage path="/memory" />);
    expect(screen.queryByRole("button", { name: "Memory settings" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Back to Settings" }));
    expect(navigate).toHaveBeenCalledWith(SETTINGS_ROUTE);
  });

  it("goes back to Settings itself on a daemon without memory", async () => {
    setMemoryRequesterForTests(() =>
      Promise.reject(new ReinRequestError(clientProto("unsupported", "memoryUnsupported"))),
    );
    render(<MemoryPage path="/memory" />);
    await screen.findByText("This daemon has no memory");
    expect(screen.queryByRole("button", { name: "Memory settings" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Back to Settings" }));
    expect(navigate).toHaveBeenCalledWith(SETTINGS_ROUTE);
  });

  it("goes back to the list from a memory's detail", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_pref" />);
    fireEvent.click(await screen.findByRole("button", { name: "Memory" }));
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "memory",
      path: "/memory",
    });
  });
});

describe("a memory's detail", () => {
  it("shows provenance, facts and history, and links the source thread", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_03" />);
    expect(
      await screen.findByRole("heading", {
        name: "Auth tests are flaky when the fixture clock is real",
      }),
    ).toBeTruthy();
    expect(document.body.textContent).toContain("Saved by Claude Code");
    expect(document.body.textContent).toContain("Lesson");
    expect(await screen.findByRole("heading", { name: "History" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Fix flaky auth test" }));
    expect(navigate).toHaveBeenCalledWith({ kind: "thread", threadId: "thr_a" });
  });

  it("deletes after a confirmation that says threads keep what they were shown", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_04" />);
    await screen.findByRole("heading", { name: "Generated bindings come from the protocol test" });
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const confirm = await screen.findByRole("alertdialog");
    expect(confirm.textContent).toContain(
      "Threads that already received this note keep it in their history until they compact or start fresh.",
    );
    fireEvent.click(within(confirm).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(requests.some((request) => request.type === "delete")).toBe(true));
    expect(getMemoryState().missing.mem_04).toBe(true);
  });

  it("accepts an agent's proposed change into the person's memory", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_08" />);
    const card = await screen.findByRole("region", { name: "Waiting for you" });
    await waitFor(() =>
      expect(card.textContent).toContain(
        "Codex suggests changing “Run cargo clippy with -D warnings before pushing” to this.",
      ),
    );
    expect(card.textContent).toContain("fmt failed in CI");
    fireEvent.click(within(card).getByRole("button", { name: "Accept" }));
    await waitFor(() => expect(getMemoryState().items.mem_02?.body).toContain("cargo fmt"));
  });

  it("never hands the buttons of one note to the next one's", async () => {
    await turnOn();
    const view = render(<MemoryPage path="/memory/mem_04" />);
    await screen.findByRole("heading", { name: "Generated bindings come from the protocol test" });
    const before = screen.getByRole("button", { name: "Delete" });
    view.rerender(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    expect(screen.getByRole("button", { name: "Delete" })).not.toBe(before);
  });

  it("pins and archives from the header", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    fireEvent.click(screen.getByRole("button", { name: "Pin" }));
    await waitFor(() => expect(getMemoryState().items.mem_05?.pinned).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(getMemoryState().items.mem_05?.status).toBe("archived"));
    expect(await screen.findByRole("button", { name: "Restore" })).toBeTruthy();
  });
});

describe("who holds a memory (ADR-243)", () => {
  it("lists the live threads that were sent it and starts them fresh", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_01" />);
    expect(await screen.findByRole("heading", { name: "Sent to 1 live thread" })).toBeTruthy();
    const section = screen.getByRole("region", { name: "Sent to 1 live thread" });
    expect(section.textContent).toContain("A thread");
    expect(section.textContent).toContain(
      "Threads that already received this note keep it in their history until they compact or start fresh.",
    );
    fireEvent.click(within(section).getByRole("button", { name: "Start 1 thread fresh" }));
    await waitFor(() =>
      expect(requests.some((request) => request.type === "start_fresh")).toBe(true),
    );
    const started = requests.find((request) => request.type === "start_fresh");
    expect(started).toEqual({ type: "start_fresh", thread_ids: ["thr_a"] });
    await waitFor(() =>
      expect(screen.queryByRole("heading", { name: "Sent to 1 live thread" })).toBeNull(),
    );
  });

  it("offers to start holders fresh from the delete and unpin dialogs", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_01" />);
    await screen.findByRole("heading", { name: "Sent to 1 live thread" });
    fireEvent.click(screen.getByRole("button", { name: "Unpin" }));
    const unpin = await screen.findByRole("alertdialog");
    expect(unpin.textContent).toContain("Unpin this memory?");
    expect(unpin.textContent).toContain(
      "keep it in their history until they compact or start fresh",
    );
    fireEvent.click(within(unpin).getByRole("button", { name: "Unpin and start 1 thread fresh" }));
    await waitFor(() => expect(getMemoryState().items.mem_01?.pinned).toBe(false));
    await waitFor(() =>
      expect(requests.some((request) => request.type === "start_fresh")).toBe(true),
    );
  });

  it("deletes without a fresh-start offer when no live thread holds the note", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_04" />);
    await screen.findByRole("heading", { name: "Generated bindings come from the protocol test" });
    await waitFor(() =>
      expect(requests.some((request) => request.type === "deliveries")).toBe(true),
    );
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const confirm = await screen.findByRole("alertdialog");
    expect(within(confirm).queryByRole("button", { name: /start .* fresh/i })).toBeNull();
  });
});

describe("model v2 labels and review (ADR-240)", () => {
  it("labels kinds, who wrote a note and whether the person accepted it", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    const list = await screen.findByRole("list", { name: "In use" });
    expect(list.textContent).toContain("Lesson");
    expect(list.textContent).toContain("Written by you");
    expect(list.textContent).toContain("Not accepted yet");
    expect(list.textContent).toContain("Two versions");
  });

  it("accepts an agent's note from its detail", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_03" />);
    await screen.findByRole("heading", {
      name: "Auth tests are flaky when the fixture clock is real",
    });
    expect(document.body.textContent).toContain("An agent saved this note.");
    fireEvent.click(screen.getByRole("button", { name: "Accept" }));
    await waitFor(() => expect(getMemoryState().items.mem_03?.accepted).toBe(true));
    expect(requests.some((request) => request.type === "accept")).toBe(true);
  });

  it("lists both sides of a conflict pair under Needs review and keeps one", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("radio", { name: /Needs review/ }));
    const list = await screen.findByRole("list", { name: "Needs review" });
    expect(list.textContent).toContain("Release builds use the nightly toolchain");
    expect(list.textContent).toContain("Release builds use the stable toolchain");
    cleanup();
    render(<MemoryPage path="/memory/mem_12" />);
    const pair = await screen.findByRole("region", { name: "Two versions" });
    await waitFor(() => expect(pair.textContent).toContain("nightly"));
    const keep = within(pair).getAllByRole("button", { name: "Keep this one" });
    expect(keep).toHaveLength(2);
    fireEvent.click(keep[0] as HTMLElement);
    await waitFor(() => expect(getMemoryState().items.mem_12?.conflicts_with).toBeNull());
    expect(requests).toContainEqual({ type: "resolve_conflict", keep: "mem_12" });
    await waitFor(() => expect(getMemoryState().items.mem_11?.status).toBe("superseded"));
  });

  it("filters to notes that may be out of date", async () => {
    await turnOn();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    fireEvent.click(screen.getByRole("button", { name: "May be out of date" }));
    await waitFor(() =>
      expect(
        requests.some((request) => request.type === "list" && request.filter?.out_of_date === true),
      ).toBe(true),
    );
  });

  it("never sends importance, priority or verification from the editor", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText(/Note/), { target: { value: "edited" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(requests.some((request) => request.type === "update")).toBe(true));
    const update = requests.find((request) => request.type === "update");
    const patch = update?.type === "update" ? update.patch : {};
    for (const field of ["importance", "priority", "verification", "category"]) {
      expect(Object.keys(patch)).not.toContain(field);
    }
  });
});

describe("the thread's saved-to-memory row", () => {
  function remember(output: string): ToolCall {
    return {
      tool_call_id: "call_9",
      name: "mcp__rein__memory_remember",
      status: "completed",
      summary: "",
      input: { title: "Run the suite with make check", body: "b", kind: "convention" },
      output,
      started_at: new Date().toISOString(),
      completed_at: new Date().toISOString(),
    };
  }

  it("reads Saved to memory with the title, and Undo archives the note", async () => {
    await turnOn();
    const save = memorySave(
      remember("Saved to memory: Run the suite with make check (m7k2q9a, mem_05)."),
    );
    expect(save).toEqual({
      status: "active",
      title: "Run the suite with make check",
      id: "mem_05",
    });
    render(<MemorySavedRow save={save as MemorySave} />);
    expect(screen.getByText("Saved to memory:")).toBeTruthy();
    expect(screen.getByText("Run the suite with make check")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(await screen.findByText("Removed from memory:")).toBeTruthy();
    expect(requests).toContainEqual({ type: "archive", id: "mem_05" });
  });

  it("reads the note's id from the end of the answer, not from its title", () => {
    const save = memorySave(
      remember("Saved to memory: Clear mem_cache before builds (m7k2q9a, mem_06)."),
    );
    expect(save?.id).toBe("mem_06");
  });

  it("leaves a suggestion, a duplicate or a running call to the plain row", () => {
    const suggested = memorySave(
      remember(
        'Sent "Run the suite with make check" (m7k2q9a, mem_05) to the person for review; it is not used until they accept it.',
      ),
    );
    expect(suggested?.status).toBe("suggested");
    expect(
      memorySave(remember("rein already has this note (m7k2q9a); nothing new was saved.")),
    ).toBeNull();
    expect(
      memorySave({ ...remember("Saved to memory: x (m1, mem_05)."), status: "running" }),
    ).toBeNull();
    expect(
      memorySave({ ...remember("Saved to memory: x (m1, mem_05)."), name: "Bash" }),
    ).toBeNull();
  });
});

describe("the thread's memory popover", () => {
  it("names what was sent, why and at what cost, and turns memory off for the thread", async () => {
    await turnOn();
    render(<ThreadMemoryPanel threadId="thr_a" />);
    await act(async () => {
      const { loadThreadMemory } = await import("./store");
      await loadThreadMemory("thr_a");
    });
    expect(screen.getByText("Sent this session")).toBeTruthy();
    expect(document.body.textContent).toContain("Prefers short answers with the command first");
    expect(document.body.textContent).toContain("Core");
    expect(document.body.textContent).toContain("Keywords: auth, flaky, fixture");
    expect(document.body.textContent).toContain("38 tokens");
    expect(document.body.textContent).toContain("Saved by this thread");
    // Each note with its handle, and local feedback (ADR-243).
    expect(document.body.textContent).toContain("mqqqq01");
    const notRelevant = screen.getAllByRole("button", { name: "Not relevant" });
    expect(notRelevant.length).toBeGreaterThan(0);
    fireEvent.click(notRelevant[0] as HTMLElement);
    await waitFor(() =>
      expect(requests).toContainEqual({ type: "not_relevant", id: "mem_01", thread_id: "thr_a" }),
    );
    fireEvent.click(screen.getByRole("switch", { name: "Use memory in this thread" }));
    expect(await screen.findByText(/This thread gets no memories/)).toBeTruthy();
  });
});

describe("a device that can only read memory", () => {
  async function readOnly(): Promise<void> {
    await turnOn();
    backend.editable = false;
    backend.canWrite = false;
    await act(async () => {
      await loadMemorySettings();
    });
  }

  it("lists memory without a way to write one", async () => {
    await readOnly();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    expect(screen.queryByRole("button", { name: "New memory" })).toBeNull();
  });

  it("shows a memory without pin, archive, delete or edit", async () => {
    await readOnly();
    render(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    for (const name of ["Pin", "Archive", "Delete", "Edit"]) {
      expect(screen.queryByRole("button", { name })).toBeNull();
    }
  });

  it("shows a suggestion without accept or reject, and says why", async () => {
    await readOnly();
    render(<MemoryPage path="/memory/mem_08" />);
    const card = await screen.findByRole("region", { name: "Waiting for you" });
    expect(within(card).queryByRole("button", { name: "Accept" })).toBeNull();
    expect(within(card).queryByRole("button", { name: "Reject" })).toBeNull();
    expect(card.textContent).toContain("This device can read memory but not change it.");
  });

  it("shows the thread's switch without letting it change", async () => {
    await readOnly();
    render(<ThreadMemoryPanel threadId="thr_a" />);
    await act(async () => {
      const { loadThreadMemory } = await import("./store");
      await loadThreadMemory("thr_a");
    });
    const toggle = screen.getByRole("switch", { name: "Use memory in this thread" });
    expect(toggle.hasAttribute("disabled") || toggle.getAttribute("aria-disabled") === "true").toBe(
      true,
    );
  });
});

describe("a device paired to view and approve", () => {
  // The default pairing: memories can be written and reviewed; settings,
  // export and delete-all need admin.
  async function viewAndApprove(): Promise<void> {
    await turnOn();
    backend.editable = false;
    backend.canWrite = true;
    await act(async () => {
      await loadMemorySettings();
    });
  }

  it("writes memories from the page", async () => {
    await viewAndApprove();
    render(<MemoryPage path="/memory" />);
    await screen.findByRole("list", { name: "In use" });
    expect(screen.getByRole("button", { name: "New memory" })).toBeTruthy();
  });

  it("pins, archives, edits and deletes a memory", async () => {
    await viewAndApprove();
    render(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    for (const name of ["Pin", "Archive", "Delete", "Edit"]) {
      expect(screen.getByRole("button", { name })).toBeTruthy();
    }
    fireEvent.click(screen.getByRole("button", { name: "Pin" }));
    await waitFor(() => expect(getMemoryState().items.mem_05?.pinned).toBe(true));
  });

  it("accepts and rejects suggestions", async () => {
    await viewAndApprove();
    render(<MemoryPage path="/memory/mem_08" />);
    const card = await screen.findByRole("region", { name: "Waiting for you" });
    expect(within(card).getByRole("button", { name: "Accept" })).toBeTruthy();
    expect(within(card).getByRole("button", { name: "Reject" })).toBeTruthy();
    expect(card.textContent).not.toContain("This device can read memory but not change it.");
  });

  it("turns memory off for a thread", async () => {
    await viewAndApprove();
    render(<ThreadMemoryPanel threadId="thr_a" />);
    await act(async () => {
      const { loadThreadMemory } = await import("./store");
      await loadThreadMemory("thr_a");
    });
    const toggle = screen.getByRole("switch", { name: "Use memory in this thread" });
    expect(toggle.hasAttribute("disabled")).toBe(false);
  });

  it("sees settings, export and delete-all without being able to use them", async () => {
    await viewAndApprove();
    render(<MemorySettingsForm />);
    expect(
      await screen.findByText("This device can see these settings but not change them."),
    ).toBeTruthy();
    expect(screen.getByRole("button", { name: "Export…" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Delete all" }).hasAttribute("disabled")).toBe(true);
  });
});

describe("an admin device", () => {
  it("changes settings and writes memories", async () => {
    await turnOn();
    render(<MemorySettingsForm />);
    const automatic = await screen.findByRole("switch", {
      name: "Send relevant memories with each turn",
    });
    expect(automatic.hasAttribute("disabled")).toBe(false);
    expect(screen.getByRole("button", { name: "Export…" }).hasAttribute("disabled")).toBe(false);
    cleanup();
    render(<MemoryPage path="/memory/mem_05" />);
    await screen.findByRole("heading", { name: /Relay reconnects/ });
    expect(screen.getByRole("button", { name: "Edit" })).toBeTruthy();
  });
});

describe("reviewing a suggestion with edits", () => {
  it("offers only the title and body for a proposed change", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_08" />);
    const card = await screen.findByRole("region", { name: "Waiting for you" });
    fireEvent.click(within(card).getByRole("button", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).queryByText("Kind")).toBeNull();
    expect(dialog.textContent).toContain(
      "Accepting changes only the title and body of the memory it is about.",
    );
  });

  it("is refused with a field a proposed change does not carry, as the daemon refuses it", async () => {
    await turnOn();
    const patches: MemoryPatch[] = [{ local_only: true }];
    for (const patch of patches) {
      const reply = new Promise<ResponseBody>((resolve, reject) => {
        backend.handle(
          { type: "review", id: "mem_08", decision: { decision: "edit", patch } },
          {
            ok: resolve,
            err: (code) => reject(new Error(code)),
            transient: () => {},
            threadTitle: () => null,
          },
        );
      });
      await expect(reply).rejects.toThrow("invalid_request");
    }
  });

  it("offers the kind for a new memory an agent suggested", async () => {
    await turnOn();
    render(<MemoryPage path="/memory/mem_07" />);
    const card = await screen.findByRole("region", { name: "Waiting for you" });
    fireEvent.click(within(card).getByRole("button", { name: "Edit" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getAllByText("Kind").length).toBeGreaterThan(0);
  });
});

describe("Settings → Memory and Labs", () => {
  it("turns memory on from Labs and says what off means", async () => {
    render(<MemoryLabsGroup />);
    const toggle = await screen.findByRole("switch", { name: "Cross-harness memory" });
    expect(document.body.textContent).toContain("Off: agents get no memories");
    fireEvent.click(toggle);
    await waitFor(() => expect(getMemoryState().settings?.settings.enabled).toBe(true));
  });

  it("opens the memory list from the top of the page, its only way in (ADR-166)", async () => {
    await turnOn();
    render(<MemorySettingsForm />);
    const open = await screen.findByRole("button", { name: "Open Memory" });
    const firstHeading = screen.getByRole("heading", {
      level: 2,
      name: "Sending memories to agents",
    });
    // It comes before every settings group, not at the bottom under Storage.
    expect(
      open.compareDocumentPosition(firstHeading) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    fireEvent.click(open);
    expect(navigate).toHaveBeenCalledWith({
      kind: "placeholder",
      surface: "memory",
      path: "/memory",
    });
  });

  it("offers no way to the list while memory is off", async () => {
    render(<MemorySettingsForm />);
    expect(await screen.findByText("Memory is off")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open Memory" })).toBeNull();
  });

  it("keeps storage, export and delete-all while memory is off", async () => {
    render(<MemorySettingsForm />);
    expect(await screen.findByText("Memory is off")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Export…" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Delete all" })).toBeTruthy();
    expect(await screen.findByText(/in use · /)).toBeTruthy();
  });

  it("changes retrieval, budgets and a project's exclusion", async () => {
    await turnOn();
    render(<MemorySettingsForm />);
    const automatic = await screen.findByRole("switch", {
      name: "Send relevant memories with each turn",
    });
    fireEvent.click(automatic);
    await waitFor(() =>
      expect(getMemoryState().settings?.settings.automatic_retrieval).toBe(false),
    );
    const rein = screen.getByRole("switch", { name: "Use memory in rein" });
    fireEvent.click(rein);
    await waitFor(() =>
      expect(
        getMemoryState().settings?.projects.find((p) => p.display_name === "rein")?.excluded,
      ).toBe(true),
    );
  });

  it("deletes everything only after a confirmation", async () => {
    await turnOn();
    render(<MemorySettingsForm />);
    fireEvent.click(await screen.findByRole("button", { name: "Delete all" }));
    const confirm = await screen.findByRole("alertdialog");
    expect(confirm.textContent).toContain("Thread history is not touched.");
    fireEvent.click(within(confirm).getByRole("button", { name: "Delete all" }));
    await waitFor(() =>
      expect(requests.some((request) => request.type === "delete_all")).toBe(true),
    );
    await act(async () => {
      await loadMemorySettings();
    });
    expect(getMemoryState().settings?.projects.every((p) => p.memory_count === 0)).toBe(true);
  });
});
