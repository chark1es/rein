// @vitest-environment jsdom

import {
  act,
  cleanup,
  createEvent,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { PANE_NAMESPACES } from "@/components/shell/lazyPanes";
import type { HarnessKind, HarnessModel, HarnessModelCatalog, HostSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

const mock = vi.hoisted(() => {
  const state: {
    connection: { status: string };
    hosts: Record<string, HostSummary>;
    localHostId: string | null;
    /** The computer in front and what each connected computer says of itself (ADR-141). */
    focus: string | null;
    machines: Record<string, { name: string; named?: boolean }>;
    threads: Record<string, unknown>;
    logs: Record<string, unknown>;
    /** One computer: the heading's project list reads these. */
    elsewhere: Record<string, unknown>;
    ui: {
      newThreadOpen: boolean;
      newThreadChooserOpen?: boolean;
      newThreadPreset: {
        host: string;
        workspace?: string;
        chat?: boolean;
        auto?: true;
        carry?: unknown;
        aside?: true;
        machine?: string;
      } | null;
      /** What is under the draft: a thread, or the start screen (`inbox`). */
      route: { kind: string };
    };
  } = {
    connection: { status: "online" },
    hosts: {},
    localHostId: null,
    focus: "local",
    machines: {},
    threads: {},
    logs: {},
    elsewhere: {},
    ui: { newThreadOpen: true, newThreadPreset: null, route: { kind: "thread" } },
  };
  const harness: {
    agents: unknown[];
    probes: Record<string, unknown>;
    probeErrors: Record<string, string>;
    probing: Record<string, boolean>;
    rows: unknown[];
    loaded: boolean;
  } = {
    agents: [],
    probes: {},
    probeErrors: {},
    probing: {},
    rows: [],
    loaded: false,
  };
  type Submission = { keys: string[]; attachments: unknown[] };
  /** The press's snapshot of the tray: chip i has item id `att-i`. */
  const submissionOf = (items: unknown[]): Submission => ({
    keys: items.map((_, index) => `att-${index}`),
    attachments: [...items],
  });
  const attachments = {
    attachments: [] as unknown[],
    tasks: [] as unknown[],
    uploading: false,
    failed: false as boolean,
    blockedReason: null as string | null,
    inputRef: { current: null },
    addFiles: () => undefined,
    addPastedText: () => false,
    openPicker: () => undefined,
    onInputChange: () => undefined,
    remove: () => undefined,
    retry: () => undefined,
    restore: (_attachments: unknown[]) => undefined,
    /** What Start captures and confirms; null when the check found a file gone. */
    prepareSubmit: async (): Promise<Submission | null> => submissionOf(attachments.attachments),
  };
  const request = vi.fn(async (_body: unknown): Promise<unknown> => undefined);
  return {
    submissionOf,
    /** The front computer's client: one object, as the store keeps it. */
    client: {
      request,
      prActions: true,
      onBinary: () => () => undefined,
      onStatus: () => () => undefined,
      getSnapshot: () => ({ status: "online" }),
    },
    /** The store's subscribers (window capture's chooser wait). */
    storeListeners: new Set<() => void>(),
    addAttachmentFiles: vi.fn((_tray: string, files: readonly File[], _client: unknown) =>
      files.map((_, index) => `item-${index}`),
    ),
    projects: [] as Array<{ host: string; path: string; git: boolean }>,
    home: null as string | null,
    state,
    harness,
    attachments,
    createThread: vi.fn<(input: Record<string, unknown>) => Promise<boolean>>(),
    /** The refusal a failed start reports. */
    startError: { code: "conflict", message: "refused", hint: null } as Record<string, unknown>,
    closeNewThread: vi.fn(),
    openNewThread: vi.fn(),
    /** The store's `openNewThreadOn`: the draft it opens becomes the one shown. */
    openNewThreadOn: vi.fn(),
    pushToast: vi.fn(),
    request,
    /** Whether the daemon takes start ids (`thread_lifecycle` 5). */
    startIds: true,
    startCounter: 0,
    /** Start ids this window is running, as the real store tracks them. */
    running: new Set<string>(),
    /** The phone layout is on. */
    phone: false,
    /** The window's height, which `(max-height: …)` queries answer from. */
    height: 900,
    /** The attachment tray key the draft last asked for. */
    trayKey: "",
    realTrays: false,
    /** Every tray and file ids a draft's files were taken out of. */
    discarded: [] as { key: string; keys: readonly string[] }[],
  };
});

vi.mock("@/features/projects/store", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/features/projects/store")>();
  return {
    shortPath: real.shortPath,
    placesOf: real.placesOf,
    useProjects: (selector: (value: unknown) => unknown) =>
      selector({ projects: mock.projects, home: mock.home, byMachine: {} }),
    // The heading's project list has its own test (DraftHero.test.tsx).
    useProjectGroups: () => [],
  };
});

// The computer chip has its own test; with one computer it is the host chip.
vi.mock("./DraftMachineChip", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./DraftMachineChip")>()),
  DraftMachineChip: ({ fallback }: { fallback: unknown }) => fallback,
}));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => mock.client,
  machineRef: () => ({ machine: "local", client: mock.client }),
  clientFor: () => mock.client,
  frontMachine: () => mock.state.focus ?? "local",
  store: {
    subscribe: (listener: () => void) => {
      mock.storeListeners.add(listener);
      return () => mock.storeListeners.delete(listener);
    },
  },
  navigate: vi.fn(),
  getState: () => mock.state,
  pushToast: mock.pushToast,
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  startThread: async (input: Record<string, unknown>) => {
    const startId = typeof input.startId === "string" ? input.startId : null;
    if (startId) mock.running.add(startId);
    try {
      return (await mock.createThread(input))
        ? { ok: true }
        : { ok: false, error: mock.startError };
    } finally {
      if (startId) mock.running.delete(startId);
    }
  },
  startRunning: (startId: string) => mock.running.has(startId),
  closeNewThread: mock.closeNewThread,
  openNewThread: mock.openNewThread,
  // The heading's project list (`useProjectChooser`) with one computer.
  connectedMachines: () => [],
  sliceFor: (_key: string | null, state: unknown = mock.state) => state,
  openNewThreadOn: mock.openNewThreadOn,
  openNewChat: vi.fn(),
  openAddProject: vi.fn(),
  closeNewThreadChooser: vi.fn(),
  startIdsSupported: () => mock.startIds,
  newStartId: () => `start-${++mock.startCounter}`,
}));

vi.mock("@/features/harnesses/harnessStore", () => ({
  // The real store always carries a full state object; the dialog reads the
  // agents list and the harness rows from it.
  useHarnesses: (selector: (value: unknown) => unknown) => selector(mock.harness),
  useAcpAgents: () => undefined,
  useHarnessVersions: () => undefined,
  probeAcpAgent: () => Promise.resolve(null),
}));

vi.mock("@/features/proxy/proxyStore", () => ({
  useProxyCatalog: () => undefined,
  useProxy: () => undefined,
  proxyOverrideFor: () => null,
  proxyModelsFor: () => [],
  useProxyModels: () => () => [],
}));

vi.mock("@/hooks/use-media-query", () => ({
  useIsPhone: () => mock.phone,
  // A short window (a phone with its keyboard up) is the only other query the draft asks.
  useMediaQuery: (query: string) => {
    const max = /max-height:\s*(\d+)px/.exec(query);
    return max ? mock.height <= Number(max[1]) : false;
  },
  usePrefersReducedMotion: () => false,
}));

// Dictation stands in as a button that adds spoken words after the box's text,
// the way a finished transcript lands through the button's onChange.
vi.mock("@/features/voice/DictationButton", () => ({
  DictationButton: ({
    target,
    onChange,
  }: {
    target: { current: HTMLTextAreaElement | null };
    onChange: (value: string) => void;
  }) => (
    <button
      type="button"
      aria-label="Test dictation"
      onClick={() => onChange(`${target.current?.value ?? ""} spoken words`)}
    />
  ),
}));

vi.mock("@/lib/toast", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/toast")>()),
  pushToast: mock.pushToast,
}));

vi.mock("@/features/attachments/use-attachments", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/features/attachments/use-attachments")>();
  const tray = {
    // One tray stands in for all of them; it remembers which key it is showing.
    useAttachmentDrafts: (key: string) => {
      mock.trayKey = key;
      return mock.attachments;
    },
    readTray: () => mock.submissionOf(mock.attachments.attachments),
    takeFiles: (key: string, keys: readonly string[]) => {
      mock.discarded.push({ key, keys });
      return { unpack: () => undefined, safe: () => undefined };
    },
    restoreAttachments: () => undefined,
    isTrayStored: () => true,
    isTrayAsLoaded: () => true,
    reopenTray: () => undefined,
    persistNow: () => undefined,
    useAttachShortcut: () => undefined,
    addAttachmentFiles: mock.addAttachmentFiles,
    discardAttachmentDrafts: () => undefined,
    prepareSubmission: () => Promise.resolve(null),
    clearAttachmentDrafts: () => undefined,
    whenAttachmentKept: () => Promise.resolve(),
  };
  // The tests of whole drafts use the real trays.
  return Object.fromEntries(
    Object.entries(tray).map(([name, stand]) => [
      name,
      (...args: never[]) =>
        (
          (mock.realTrays ? real[name as keyof typeof real] : stand) as (
            ...args: never[]
          ) => unknown
        )(...args),
    ]),
  );
});

import { newThreadTrayKey } from "@/features/attachments/persistence";
import {
  addAttachmentFiles,
  discardAttachmentDrafts,
} from "@/features/attachments/use-attachments";
import { handleCaptureEvent, resetCaptureFlow } from "@/features/capture/flow";
import {
  activeCaptureSlot,
  registerCaptureSlot,
  resetCaptureSlots,
} from "@/features/capture/target";
import {
  addWords,
  isDraftStored,
  newThreadSlot,
  putDraft,
  readSlot,
  takeDraft,
} from "@/features/drafts/slot";
import { DefaultModelSettings } from "@/features/models/DefaultModelSettings";
import { modelHostKey, setDefaultModel } from "@/features/models/defaults";
import { applyCatalog, resetModelStoreForTests } from "@/features/models/modelStore";
import { receiveShares, resetShareFlow } from "@/features/share/flow";
import { savePromptInstructions, savePromptModel } from "@/features/text-generation/promptModel";
import {
  getThreadSettings,
  reloadThreadSettings,
  setDefaultPermissionMode,
} from "@/features/threads/settings";
import { setMultilineEnter } from "@/lib/chatSettings";
import { requestComposerPicker } from "@/lib/composerPickers";
import {
  readReferences,
  referencesKey,
  resetReferenceMemory,
  writeReferences,
} from "@/lib/composerReferences";
import {
  createDraftStore,
  DEFAULT_NEW_THREAD_WORKSPACE,
  flushDrafts,
  readNewThreadDraft,
  readNewThreadDraftEntry,
  writeNewThreadDraft,
} from "@/lib/drafts";
import { ownedHost, resetKeptHostsForTests, setKeptHosts, setOldOwner } from "@/lib/keptHost";
import { readPendingDraftStart, writePendingDraftStart } from "@/lib/pendingStarts";
import type { WindowCaptureBridge } from "@/lib/platform/windowCapture";
import {
  type Draft,
  MAX_STASHES,
  parseStashes,
  pushStash,
  readStashes,
  resetStashMemory,
  stashKey,
} from "@/lib/promptStash";
import type { PullRequestStart } from "@/lib/pullStart";
import { installPopupStubs } from "@/test/popups";
import { chooserOpened, reportChooser } from "./chooserOutcome";
import { clearPendingAdd, pendingAdd } from "./continueAfterAdd";
import { NewThreadView } from "./NewThreadView";
import { readHomeTarget } from "./prefs";

// The screen's own production preload list, not a hand-written superset.
await ensureNamespaces(PANE_NAMESPACES.newThreadView);

function host(hostId: string, name: string): HostSummary {
  return {
    host_id: hostId,
    name,
    platform: "linux",
    online: true,
    last_seen: "2026-01-01T00:00:00.000Z",
    harnesses: ["claude_code"],
    latency_ms: null,
    path: null,
    enabled: true,
  };
}

function listed(id: string, name: string | null = null, isDefault = false): HarnessModel {
  return { id, display_name: name, description: null, is_default: isDefault, efforts: [] };
}

/** A native list as the daemon reports it: the `default` alias, then models. */
function native(
  harness: HarnessKind,
  models: HarnessModel[],
  agentId: string | null = null,
): HarnessModelCatalog {
  return {
    harness,
    ...(agentId ? { agent_id: agentId } : {}),
    status: "ready",
    models,
    source: { kind: "harness" },
    fetched_at: "2026-11-28T00:00:00.000Z",
    error: null,
    refreshing: false,
    revision: 10,
  };
}

const CLAUDE = native("claude_code", [
  listed("model-r", "Model R", true),
  listed("model-a", "Model A"),
]);
const CODEX = native("codex", [listed("model-c", "Model C", true), listed("model-d")]);

/** The Local / New worktree menu's trigger, when the draft offers it. */
function workspaceTrigger(): HTMLElement | null {
  return screen.queryByRole("button", { name: /^Where the agent works:/ });
}

/** Opens the Local / New worktree menu and picks New worktree. */
async function chooseWorktree(): Promise<void> {
  const trigger = workspaceTrigger();
  if (!trigger) throw new Error("the draft offers a worktree");
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false, pointerType: "mouse" });
  fireEvent.click(await screen.findByRole("menuitemradio", { name: /New worktree/ }));
}

/** A share's words for the draft on screen, as the share flow adds them. */
async function shareWords(words: string): Promise<void> {
  const slot = activeCaptureSlot()?.draft;
  if (!slot) throw new Error("no draft on screen");
  await addWords(slot, words);
}

function textarea(): HTMLTextAreaElement {
  return document.getElementById("new-thread-task") as HTMLTextAreaElement;
}

/** The model trigger in the composer footer. */
function modelTrigger(): HTMLElement {
  const trigger = document.querySelector<HTMLElement>("[data-model-picker-trigger]");
  if (!trigger) throw new Error("no model control");
  return trigger;
}

/** The model id the draft will start with; "" when none is chosen. */
function modelValue(): string {
  return modelTrigger().getAttribute("data-value") ?? "";
}

/** The harness (or agent) the draft will start on, as the trigger names it. */
function providerShown(): string {
  return modelTrigger().getAttribute("aria-description")?.split(" · ")[0] ?? "";
}

/** The open model panel, or null. */
function modelPanel(): HTMLElement | null {
  return document.querySelector<HTMLElement>("[data-model-selector]");
}

/** Drafts whose opening focus has settled. */
/** Opens the model panel (harness rail, models, reasoning, speed) unless it is open. */
async function openModelPanel(): Promise<HTMLElement> {
  if (!modelPanel()) {
    await act(async () => {
      // A real click starts with a pointerdown, which ends the draft's
      // opening focus on the task box.
      fireEvent.pointerDown(modelTrigger());
      fireEvent.click(modelTrigger());
    });
  }
  const panel = modelPanel();
  if (!panel) throw new Error("the model panel did not open");
  return panel;
}

async function closeModelPanel(): Promise<void> {
  const panel = modelPanel();
  if (!panel) return;
  await act(async () => {
    fireEvent.keyDown(within(panel).queryByRole("combobox") ?? panel, { key: "Escape" });
  });
  await waitFor(() => expect(modelPanel()).toBeNull());
}

/** The panel's rail of harnesses and agents. */
function rail(): HTMLElement {
  return screen.getByRole("toolbar", { name: "Harnesses" });
}

/** The rail's tabs by name: Favorites, then each harness and agent. */
function railTabs(): string[] {
  return within(rail())
    .getAllByRole("button")
    .map((tab) => tab.getAttribute("aria-label") ?? "");
}

/** Shows one provider's models in the open panel (choosing nothing yet). */
async function browse(provider: string): Promise<void> {
  await openModelPanel();
  await act(async () => {
    fireEvent.click(within(rail()).getByRole("button", { name: provider }));
  });
}

/** A model row's visible text, without its screen-reader-only "(current)". */
function rowText(row: Element): string {
  const copy = row.cloneNode(true) as Element;
  for (const hidden of copy.querySelectorAll(".sr-only")) hidden.remove();
  return copy.textContent ?? "";
}

/** The model rows the panel lists for the tab shown. */
function modelRows(): HTMLElement[] {
  return within(modelPanel() ?? document.body)
    .queryAllByRole("option")
    .filter((row) => !row.closest("[hidden]"));
}

/** Opens the model panel on the chosen harness, reads its rows, and closes it again. */
async function modelChoicesShown(): Promise<string[]> {
  await openModelPanel();
  const rows = modelRows().map(rowText);
  await closeModelPanel();
  return rows;
}

/**
 * Picks a model from the tab shown (or `provider`'s), typing it into the
 * search: a listed id or a custom one. Picking from another provider's tab
 * chooses that harness or agent too.
 */
async function chooseModel(id: string, provider?: string): Promise<void> {
  if (provider) await browse(provider);
  else await openModelPanel();
  fireEvent.change(screen.getByRole("combobox", { name: /^Search .+ models$/ }), {
    target: { value: id },
  });
  // The search keeps the rows whose id matches; a row shows its name, so an
  // id that is listed is the one row left, and any other id is "Use “…”".
  const rows = modelRows();
  const row =
    rows.find((candidate) => candidate.textContent?.includes(`“${id}”`)) ??
    rows.find((candidate) => rowText(candidate) === id) ??
    (rows.length === 1 ? rows[0] : undefined);
  if (!row) throw new Error(`no row for ${id}`);
  await act(async () => {
    fireEvent.click(row);
  });
}

/** Clicks the model row named `name` in the tab shown (or `provider`'s). */
async function pickRow(name: string, provider?: string): Promise<void> {
  if (provider) await browse(provider);
  else await openModelPanel();
  const row = modelRows().find((candidate) => rowText(candidate) === name);
  if (!row) throw new Error(`no row named ${name}`);
  await act(async () => {
    fireEvent.click(row);
  });
}

/** The panel's reasoning levels, or null when the model offers none. */
function effortGroup(): HTMLElement | null {
  return screen.queryByRole("group", { name: "Reasoning effort" });
}

/** The reasoning levels the open panel offers. */
function levelButtons(): HTMLElement[] {
  const group = effortGroup();
  if (!group) throw new Error("no reasoning levels");
  return within(group).getAllByRole("button");
}

describe("NewThreadView drafts", () => {
  beforeAll(installPopupStubs);

  beforeEach(() => {
    cleanup();
    flushDrafts();
    window.localStorage.clear();
    mock.state.connection.status = "online";
    mock.state.hosts = {};
    mock.state.localHostId = null;
    mock.state.focus = "local";
    mock.state.machines = {};
    mock.state.threads = {};
    mock.state.logs = {};
    mock.pushToast.mockReset();
    setMultilineEnter(false);
    mock.state.ui.newThreadOpen = true;
    mock.state.ui.newThreadChooserOpen = false;
    mock.state.ui.route = { kind: "thread" };
    mock.phone = false;
    mock.height = 900;
    // The chooser (or a project's own action) names the folder.
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: DEFAULT_NEW_THREAD_WORKSPACE };
    mock.harness.agents = [];
    mock.harness.probes = {};
    mock.harness.probeErrors = {};
    mock.harness.probing = {};
    // Detection has answered: Claude Code and Codex are installed. A test
    // about detection itself overrides these.
    mock.harness.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "codex", installed: "0.171.0" },
    ];
    mock.harness.loaded = true;
    mock.projects = [];
    mock.home = null;
    mock.createThread.mockReset();
    mock.startIds = true;
    mock.startCounter = 0;
    mock.running.clear();
    mock.attachments.attachments = [];
    mock.attachments.prepareSubmit = async () => mock.submissionOf(mock.attachments.attachments);
    mock.attachments.blockedReason = null;
    mock.attachments.failed = false;
    mock.discarded = [];
    mock.startError = { code: "conflict", message: "refused", hint: null };
    mock.closeNewThread.mockReset();
    mock.openNewThread.mockReset();
    mock.openNewThreadOn.mockReset();
    mock.openNewThreadOn.mockImplementation(
      (place: { machine: string; host: string; workspace?: string }, extra: object = {}) => {
        mock.state.ui.newThreadPreset = {
          ...(place.workspace === undefined
            ? { host: place.host, chat: true }
            : { host: place.host, workspace: place.workspace }),
          machine: place.machine,
          ...extra,
        } as typeof mock.state.ui.newThreadPreset;
        return true;
      },
    );
    // The daemon detected these at startup; the dialog never asks itself.
    resetModelStoreForTests({
      catalogs: { claude_code: CLAUDE, codex: CODEX },
      loaded: true,
    });
    setDefaultPermissionMode("approval_required");
  });

  const computer = modelHostKey("local", "host_a");

  afterEach(() => {
    cleanup();
    setDefaultModel(computer, "primary", null);
    setDefaultModel(computer, "project:prj_api", null);
  });

  it("uses the pinned generator for a draft without starting a thread", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    savePromptModel(null, { generator_id: "gen", model: "pinned" });
    savePromptInstructions(null, "Use bullets.");
    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    mock.request.mockResolvedValueOnce({ type: "prompt_enhanced", text: "Better draft" });
    fireEvent.change(textarea(), { target: { value: "draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Enhance prompt" }));
    await waitFor(() => expect(textarea().value).toBe("Better draft"));
    expect(mock.request).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "enhance_prompt",
        prompt: "draft",
        instructions: "Use bullets.",
        model: "pinned",
        generator_id: "gen",
      }),
      { timeoutMs: 130_000 },
    );
    expect(mock.createThread).not.toHaveBeenCalled();
  });

  it("keeps the task box and Start disabled until a host is bound", async () => {
    mock.state.hosts = {};
    mock.state.localHostId = null;

    const view = render(<NewThreadView />);

    expect(textarea().disabled).toBe(true);
    expect(textarea().placeholder).toBe("Connecting…");
    expect((screen.getByRole("button", { name: "Start" }) as HTMLButtonElement).disabled).toBe(
      true,
    );

    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    view.rerender(<NewThreadView />);

    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(textarea().placeholder).not.toBe("Connecting…");
  });

  it("disables the task box again after closing and reopening before a host resolves", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));

    mock.state.ui.newThreadOpen = false;
    view.rerender(<NewThreadView />);

    // Reopen while no host is known yet: the old binding must not survive.
    mock.state.hosts = {};
    mock.state.localHostId = null;
    mock.state.ui.newThreadOpen = true;
    view.rerender(<NewThreadView />);

    await waitFor(() => expect(textarea().disabled).toBe(true));
    expect(textarea().placeholder).toBe("Connecting…");
    expect((screen.getByRole("button", { name: "Start" }) as HTMLButtonElement).disabled).toBe(
      true,
    );
  });

  it("adopts the default host and its saved draft when the host resolves", async () => {
    writeNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE, "saved prompt");
    flushDrafts();

    const view = render(<NewThreadView />);
    expect(textarea().value).toBe("");

    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    view.rerender(<NewThreadView />);

    await waitFor(() => expect(textarea().value).toBe("saved prompt"));
  });

  it("switches host and draft together when the user picks another online host", async () => {
    writeNewThreadDraft("host_b", DEFAULT_NEW_THREAD_WORKSPACE, "for beta");
    flushDrafts();
    mock.state.hosts = { host_a: host("host_a", "alpha"), host_b: host("host_b", "beta") };
    mock.state.localHostId = null;

    render(<NewThreadView />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy());

    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: alpha" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    const option = await screen.findByRole("menuitemradio", { name: /beta/ });
    fireEvent.click(option);

    await waitFor(() => expect(textarea().value).toBe("for beta"));
    expect(screen.getByRole("button", { name: "Host: beta" })).toBeTruthy();
  });

  it("does not offer a host switched off in Connect", async () => {
    mock.state.hosts = {
      host_a: host("host_a", "alpha"),
      host_b: { ...host("host_b", "beta"), enabled: false },
    };
    mock.state.localHostId = null;

    render(<NewThreadView />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy());

    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: alpha" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    await screen.findByRole("menuitemradio", { name: /alpha/ });
    expect(screen.queryByRole("menuitemradio", { name: /beta/ })).toBeNull();
  });

  it("rebinds a chosen host that stops being eligible", async () => {
    writeNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE, "for alpha");
    writeNewThreadDraft("host_b", DEFAULT_NEW_THREAD_WORKSPACE, "for beta");
    flushDrafts();
    mock.state.hosts = { host_a: host("host_a", "alpha"), host_b: host("host_b", "beta") };
    mock.state.localHostId = null;

    const view = render(<NewThreadView />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy());

    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: alpha" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /beta/ }));
    await waitFor(() => expect(textarea().value).toBe("for beta"));

    // The user's chosen host is gone; the dialog falls back to the default.
    mock.state.hosts = { host_a: host("host_a", "alpha") };
    view.rerender(<NewThreadView />);

    await waitFor(() => expect(textarea().value).toBe("for alpha"));
    expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy();
  });

  it("rebinds to the daemon's own host when it arrives before the user picks one", async () => {
    writeNewThreadDraft("host_local", DEFAULT_NEW_THREAD_WORKSPACE, "local draft");
    flushDrafts();
    mock.state.hosts = { host_remote: host("host_remote", "alpha") };
    mock.state.localHostId = null;

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().value).toBe(""));
    expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy();

    mock.state.hosts = {
      host_remote: host("host_remote", "alpha"),
      host_local: host("host_local", "zulu"),
    };
    mock.state.localHostId = "host_local";
    view.rerender(<NewThreadView />);

    await waitFor(() => expect(textarea().value).toBe("local draft"));
    expect(screen.getByRole("button", { name: "Host: zulu" })).toBeTruthy();
  });

  it("does nothing on Cmd+Enter before a host resolves", () => {
    mock.state.hosts = {};
    mock.state.localHostId = null;

    render(<NewThreadView />);
    fireEvent.change(textarea(), { target: { value: "typed before a host" } });
    fireEvent.keyDown(textarea(), { key: "Enter", metaKey: true });

    expect(mock.createThread).not.toHaveBeenCalled();
    expect(
      Object.keys(window.localStorage).filter((key) => key.startsWith("rein.newThread.workspace.")),
    ).toEqual([]);
  });

  it("falls back to the daemon's cached models when the probe answer carries an error", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [{ id: "cached-model", name: "Cached" }],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // The probe completed, but the agent failed its handshake: its error is on
    // the answer, not a rejected request.
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [],
        modes: [],
        error: "the agent exited before the handshake",
      },
    };

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    // The agent's tab already lists the daemon's stored models.
    await browse("Demo agent");
    expect(modelRows().map(rowText)).toEqual(["cached-model"]);
    await chooseModel("cached-model");

    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    const options = await modelChoicesShown();
    expect(options).toEqual(["cached-model"]);
    expect(screen.getByText("the agent exited before the handshake")).toBeTruthy();
  });

  it("keeps the agent's own default first after a probe, and starts on it when picked", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [
          { id: "first-model", name: "First" },
          { id: "second-model", name: "Second" },
        ],
        modes: [],
        error: null,
      },
    };
    applyCatalog(native("acp", [listed("agent-main", "Main", true)], "demo"));

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    // The probe's models follow the model the agent opens on; no "Default"
    // placeholder is offered.
    await browse("Demo agent");
    expect(modelRows().map(rowText)).toEqual(["Main", "first-model", "second-model"]);
    await pickRow("Main");
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));

    expect(modelValue()).toBe("agent-main");
  });

  it("blocks even an Approval required default when the agent lists only custom modes", async () => {
    setDefaultPermissionMode("approval_required");
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // An agent with its own mode ids: rein maps none of them.
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [
          { id: "code", name: "Code", description: null },
          { id: "architect", name: "Architect", description: null },
        ],
        error: null,
      },
    };

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await chooseModel("demo-model", "Demo agent");

    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    fireEvent.change(textarea(), { target: { value: "review first" } });
    expect(screen.queryByRole("button", { name: /^Permissions:/ })).toBeNull();
    expect(screen.getByText(/no compatible permission mode/i)).toBeTruthy();
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    await chooseModel("model-r", "Claude Code");
    expect(start.disabled).toBe(false);
    expect(screen.getByRole("button", { name: "Permissions: Approval required" })).toBeTruthy();
  });

  it("shows no mode picker until the agent names any mode", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // The agent advertises no mode catalogue at all. rein cannot map a mode it
    // was never told about, so all four rein modes must not be offered.
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [],
        error: null,
      },
    };

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await chooseModel("demo-model", "Demo agent");

    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    fireEvent.pointerDown(screen.getByRole("button", { name: /^Permissions:/ }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    expect(await screen.findByText(/the agent manages its own mode/)).toBeTruthy();
    expect(screen.queryAllByRole("menuitemradio")).toHaveLength(0);
  });

  it("lists detected harnesses, then configured agents, down the picker's rail", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "codex", installed: "0.171.0" },
    ];
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await openModelPanel();
    expect(railTabs()).toEqual(["Favorites", "Claude Code", "Codex", "Demo agent"]);
    // The panel opens on the chosen harness's tab.
    const pressed = within(rail())
      .getAllByRole("button")
      .filter((tab) => tab.getAttribute("aria-pressed") === "true")
      .map((tab) => tab.getAttribute("aria-label"));
    expect(pressed).toEqual(["Claude Code"]);
    expect(screen.getByRole("combobox", { name: "Search Claude Code models" })).toBeTruthy();
  });

  it("offers an agent with a fixed folder in a chat draft only as unavailable, with why", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code"] },
    };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true };
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "claude_code", installed: "2.1.329" }];
    const agent = (id: string, name: string, workingDir: unknown) => ({
      id,
      name,
      command: id,
      env: {},
      working_dir: workingDir,
      installed: true,
      models: [{ id: `${id}-model`, name }],
      modes: [],
      version: null,
      path: `/usr/bin/${id}`,
    });
    mock.harness.agents = [
      agent("pinned", "Pinned agent", { kind: "fixed_path", path: "/srv/agent-home" }),
      agent("roaming", "Roaming agent", { kind: "thread_workspace" }),
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await openModelPanel();
    expect(railTabs()).toEqual(["Favorites", "Claude Code", "Pinned agent", "Roaming agent"]);

    // The pinned agent can be browsed, says why it can't start a chat, and
    // ignores a pick.
    await browse("Pinned agent");
    expect(
      within(await openModelPanel()).getByText("Runs in its own folder, so it can't start a chat", {
        selector: "p",
      }),
    ).toBeTruthy();
    await pickRow("pinned-model");
    expect(providerShown()).toBe("Claude Code");
    expect(modelPanel()).not.toBeNull();

    await browse("Roaming agent");
    expect(
      within(await openModelPanel()).queryByText(
        "Runs in its own folder, so it can't start a chat",
        {
          selector: "p",
        },
      ),
    ).toBeNull();
    await pickRow("roaming-model");
    await waitFor(() => expect(providerShown()).toBe("Roaming agent"));
  });

  it("offers only installed harnesses, and a missing agent only as unavailable", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex", "opencode"] },
    };
    mock.state.localHostId = "host_a";
    // The host advertises three, but only Codex was found on this machine.
    mock.harness.rows = [
      { harness: "claude_code", installed: null },
      { harness: "codex", installed: "0.171.0" },
      { harness: "opencode", installed: null },
    ];
    mock.harness.agents = [
      {
        id: "gone",
        name: "Gone agent",
        command: "gone-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: false,
        models: [{ id: "gone-model", name: "Gone" }],
        modes: [],
        version: null,
        path: null,
      },
    ];

    render(<NewThreadView />);
    // Claude Code is not installed, so the draft starts on Codex instead.
    await waitFor(() => expect(providerShown()).toBe("Codex"));
    await openModelPanel();
    expect(railTabs()).toEqual(["Favorites", "Codex", "Gone agent"]);

    // The missing agent says so, and picking its model changes nothing.
    await browse("Gone agent");
    expect(
      within(await openModelPanel()).getByText("Gone agent · not installed", { selector: "p" }),
    ).toBeTruthy();
    await pickRow("gone-model");
    expect(providerShown()).toBe("Codex");
  });

  it("keeps Start disabled while no harness is installed", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.rows = [
      { harness: "claude_code", installed: null },
      { harness: "codex", installed: null },
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    expect(start.getAttribute("aria-description")).toBe("Install a harness to start a thread.");
    // Nothing to choose: the picker says why and does not open.
    expect(modelTrigger().textContent).toContain("No harness detected");
    expect((modelTrigger() as HTMLButtonElement).disabled).toBe(true);
  });

  it("offers no harness until detection answers", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.rows = [];
    mock.harness.loaded = false;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    expect(start.getAttribute("aria-description")).toBe("Detecting harnesses…");
    // The picker shows a skeleton, not words, while the harnesses are read.
    expect(document.querySelector("[data-model-selector-loading]")).not.toBeNull();
    expect(modelTrigger().textContent).not.toContain("Detecting");
  });

  it("keeps the loading skeleton while host.harnesses_detecting is true after a fast daemon start (ADR-178)", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: [], harnesses_detecting: true },
    };
    mock.state.localHostId = "host_a";
    mock.harness.rows = [
      { harness: "claude_code", installed: null },
      { harness: "codex", installed: null },
    ];
    mock.harness.loaded = true;

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    expect(start.getAttribute("aria-description")).toBe("Detecting harnesses…");
    expect(document.querySelector("[data-model-selector-loading]")).not.toBeNull();
    expect(modelTrigger().textContent).not.toContain("No harness detected");

    // Once background detection completes and pushes hosts_changed, the picker
    // leaves the skeleton state immediately.
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"], harnesses_detecting: false },
    };
    mock.harness.rows = [{ harness: "codex", installed: "/usr/bin/codex" }];
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(document.querySelector("[data-model-selector-loading]")).toBeNull());
    expect(modelTrigger().textContent).not.toContain("No harness detected");
  });

  describe("draft permissions", () => {
    const agent = (ids: string[]) => ({
      id: "demo",
      name: "Demo agent",
      working_dir: { kind: "thread_workspace" },
      installed: true,
      models: [{ id: "demo-model", name: "Demo" }],
      modes: ids.map((id) => ({ id, name: id })),
    });
    const shown = () =>
      screen.getByRole("button", { name: /^Permissions:/ }).getAttribute("aria-label");
    const pickApproval = async () => {
      fireEvent.pointerDown(screen.getByRole("button", { name: /^Permissions:/ }), {
        button: 0,
        ctrlKey: false,
        pointerType: "mouse",
      });
      fireEvent.click(await screen.findByRole("menuitemradio", { name: "Approval required" }));
      expect(shown()).toBe("Permissions: Approval required");
    };

    beforeEach(() => {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.createThread.mockResolvedValue(true);
      setDefaultPermissionMode("full_access");
    });

    it("restores Full access on the home draft when the only agent reports its modes late", async () => {
      mock.state.ui.route = { kind: "inbox" };
      mock.state.ui.newThreadPreset = { host: "host_a", chat: true, auto: true };
      reloadThreadSettings();
      mock.harness.rows = [];
      mock.harness.agents = [agent([])];
      mock.harness.probing = { demo: true };
      applyCatalog(native("acp", [listed("demo-model", "Demo", true)], "demo"));
      const view = render(<NewThreadView />);
      await waitFor(() => expect(providerShown()).toBe("Demo agent"));
      fireEvent.change(textarea(), { target: { value: "work on it" } });
      const picker = screen.getByRole("button", { name: /^Permissions:/ }) as HTMLButtonElement;
      expect(picker.disabled).toBe(true);
      expect(screen.getByText("Checking permission modes…")).toBeTruthy();
      mock.harness.probing = {};
      mock.harness.probes = { demo: agent(["ask", "bypassPermissions"]) };
      view.rerender(<NewThreadView />);
      expect(shown()).toBe("Permissions: Full access");
      expect(screen.getByRole("button", { name: /^Permissions:/ })).toBe(picker);
      expect(picker.disabled).toBe(false);
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ runtimeMode: "full_access" });
    });

    it("waits before sending a fallback while a fresh mode list is on the way", async () => {
      mock.harness.agents = [agent(["ask"])];
      mock.harness.probing = { demo: true };
      const view = render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      fireEvent.change(textarea(), { target: { value: "work on it" } });
      expect((screen.getByRole("button", { name: "Start" }) as HTMLButtonElement).disabled).toBe(
        true,
      );
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await act(async () => {});
      expect(mock.createThread).not.toHaveBeenCalled();
      mock.harness.probing = {};
      mock.harness.probeErrors = { demo: "Probe refused" };
      view.rerender(<NewThreadView />);
      expect(screen.getByText(/doesn’t offer Full access/)).toBeTruthy();
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        runtimeMode: "approval_required",
      });
      expect(getThreadSettings().defaultPermissionMode).toBe("full_access");
    });

    it("sends the checked fallback as an explicit choice after switching harnesses", async () => {
      mock.harness.agents = [agent(["ask"])];
      mock.harness.probes = { demo: agent(["ask"]) };
      render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      fireEvent.change(textarea(), { target: { value: "review first" } });
      expect(screen.getByText(/doesn’t offer Full access/)).toBeTruthy();
      await pickApproval();
      await chooseModel("model-r", "Claude Code");
      expect(shown()).toBe("Permissions: Approval required");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        runtimeMode: "approval_required",
      });
    });

    it("returns to Full access after a phone draft switches away from an unsupported agent", async () => {
      mock.phone = true;
      mock.harness.agents = [agent(["ask"])];
      mock.harness.probes = { demo: agent(["ask"]) };
      render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      expect(shown()).toBe("Permissions: Approval required");
      expect(screen.getByRole("button", { name: /^Permissions:/ }).textContent).toBe("");
      await chooseModel("model-r", "Claude Code");
      expect(shown()).toBe("Permissions: Full access");
      expect(screen.queryByText(/doesn’t offer Full access/)).toBeNull();
    });

    it("keeps an explicit choice with its saved draft across settings changes, projects and reload", async () => {
      const view = render(<NewThreadView />);
      fireEvent.change(textarea(), { target: { value: "review first" } });
      await pickApproval();
      act(() => setDefaultPermissionMode("plan"));
      expect(shown()).toBe("Permissions: Approval required");
      act(() => setDefaultPermissionMode("full_access"));
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/other" };
      view.rerender(<NewThreadView />);
      expect(shown()).toBe("Permissions: Full access");
      flushDrafts();
      view.unmount();
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: DEFAULT_NEW_THREAD_WORKSPACE };
      render(<NewThreadView />);
      expect(textarea().value).toBe("review first");
      expect(shown()).toBe("Permissions: Approval required");
    });

    it("explains when an agent manages its own mode and leaves the default intact", async () => {
      mock.harness.agents = [agent([])];
      mock.harness.probes = { demo: agent([]) };
      render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      expect(screen.getByText(/manages its own permissions/).textContent).toContain(
        "Approval required",
      );
      expect(shown()).toBe("Permissions: Approval required");
      expect(getThreadSettings().defaultPermissionMode).toBe("full_access");
      fireEvent.change(textarea(), { target: { value: "review first" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        runtimeMode: "approval_required",
      });
    });

    it("blocks button and keyboard starts when none of the agent’s modes are compatible", async () => {
      mock.harness.agents = [agent(["ask"])];
      mock.harness.probes = { demo: agent(["custom"]) };
      render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      fireEvent.change(textarea(), { target: { value: "review first" } });
      const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
      fireEvent.click(start);
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await act(async () => {});
      expect(mock.createThread).not.toHaveBeenCalled();
      expect(start.disabled).toBe(true);
      expect(screen.getByText(/no compatible permission mode/i)).toBeTruthy();
      expect(screen.queryByRole("button", { name: /Permissions: Approval required/ })).toBeNull();
      expect(getThreadSettings().defaultPermissionMode).toBe("full_access");
    });

    it("explains an unsuccessful check with no cached modes and allows Approval required", async () => {
      mock.harness.agents = [agent([])];
      mock.harness.probeErrors = { demo: "Probe refused" };
      render(<NewThreadView />);
      await chooseModel("demo-model", "Demo agent");
      expect(
        screen.getByText(/couldn’t check this agent’s permission modes/).textContent,
      ).toContain("Approval required");
      expect(screen.queryByText(/manages its own permissions/)).toBeNull();
      expect(
        (screen.getByRole("button", { name: /^Permissions:/ }) as HTMLButtonElement).disabled,
      ).toBe(true);
      fireEvent.change(textarea(), { target: { value: "review first" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        runtimeMode: "approval_required",
      });
    });

    it("puts the explicit choice aside with its prompt and restores both together", async () => {
      render(<NewThreadView />);
      await pickApproval();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      const stash = () => fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      stash();
      expect(shown()).toBe("Permissions: Full access");
      fireEvent.change(textarea(), { target: { value: "second task" } });
      stash();
      stash();
      expect(textarea().value).toBe("second task");
      expect(shown()).toBe("Permissions: Full access");
      fireEvent.change(textarea(), { target: { value: "" } });
      stash();
      expect(textarea().value).toBe("first task");
      expect(shown()).toBe("Permissions: Approval required");
      expect(readNewThreadDraftEntry("host_a", DEFAULT_NEW_THREAD_WORKSPACE).pickedMode).toBe(
        "approval_required",
      );
    });

    it("restores a refused start’s permission from the stash after sending another draft", async () => {
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      render(<NewThreadView />);
      await pickApproval();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      const background = () =>
        fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      background();
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      fireEvent.change(textarea(), { target: { value: "second task" } });
      await act(async () => finish(false));
      expect(shown()).toBe("Permissions: Full access");
      background();
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
      expect(mock.createThread.mock.calls[1]?.[0]).toMatchObject({
        prompt: "second task",
        runtimeMode: "full_access",
      });
      fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      expect(textarea().value).toBe("first task");
      expect(shown()).toBe("Permissions: Approval required");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(3));
      expect(mock.createThread.mock.calls[2]?.[0]).toMatchObject({
        prompt: "first task",
        runtimeMode: "approval_required",
      });
    });

    it("leaves another folder's newer draft and its pick alone when a full stash gets the refused one", async () => {
      const key = stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      for (let index = 0; index < MAX_STASHES; index += 1) {
        pushStash(key, { text: `kept ${index}`, attachments: [], references: [], at: index });
      }
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      const view = render(<NewThreadView />);
      await pickApproval();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/other" };
      view.rerender(<NewThreadView />);
      writeNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE, "second task", {
        pickedMode: "plan",
      });
      await act(async () => finish(false));
      expect(readNewThreadDraftEntry("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toMatchObject({
        text: "second task",
        pickedMode: "plan",
      });
      expect(readStashes(key)).toHaveLength(MAX_STASHES + 1);
      expect(readStashes(key).at(-1)).toMatchObject({
        text: "first task",
        pickedMode: "approval_required",
      });
    });

    it("restores the chosen mode along with a refused background prompt", async () => {
      mock.createThread.mockResolvedValue(false);
      render(<NewThreadView />);
      await pickApproval();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await waitFor(() => expect(textarea().value).toBe("first task"));
      expect(shown()).toBe("Permissions: Approval required");
    });

    it("moves an explicit choice with the prompt only into an empty draft on another computer", async () => {
      const view = render(<NewThreadView />);
      fireEvent.change(textarea(), { target: { value: "read first" } });
      await pickApproval();
      const moveTo = (hostId: string) => {
        mock.state.hosts = { [hostId]: host(hostId, hostId) };
        mock.state.localHostId = hostId;
        mock.state.ui.newThreadPreset = {
          host: hostId,
          workspace: "/api",
          carry: { text: "read first", pickedMode: "approval_required" },
        };
        view.rerender(<NewThreadView />);
      };
      moveTo("host_b");
      expect(textarea().value).toBe("read first");
      expect(shown()).toBe("Permissions: Approval required");

      writeNewThreadDraft("host_c", "/api", "existing", { pickedMode: "plan" });
      moveTo("host_c");
      expect(textarea().value).toBe("existing");
      expect(shown()).toBe("Permissions: Plan");
    });

    it("starts the next draft on the default after a background start", async () => {
      render(<NewThreadView />);
      await pickApproval();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        runtimeMode: "approval_required",
      });
      expect(shown()).toBe("Permissions: Full access");
    });
  });

  it("offers Plan at creation and keeps a Plan default", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    setDefaultPermissionMode("plan");

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    // Claude Code has a real plan mode, so the draft offers it and does not
    // coerce the device's Plan default to the first row.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Permissions: Plan" })).toBeTruthy(),
    );
  });

  it("offers the agent's own mode ids at creation", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [
          { id: "acceptEdits", name: "Accept edits", description: null },
          { id: "bypassPermissions", name: "Bypass", description: null },
        ],
        error: null,
      },
    };

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await chooseModel("demo-model", "Demo agent");

    // The daemon maps these ids to auto-accept-edits and full-access, so the
    // dialog offers them instead of deciding the agent manages its own mode.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Permissions: Auto-accept edits" })).toBeTruthy(),
    );
  });

  it("shows a fixed working directory and starts the thread there", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "fixed_path", path: "/srv/agent-home" },
        installed: true,
        models: [],
        modes: [{ id: "default", name: "Default", description: null }],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [{ id: "default", name: "Default", description: null }],
        error: null,
      },
    };

    applyCatalog(native("acp", [listed("agent-main", "Main", true)], "demo"));

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() =>
      expect(screen.getByText("This agent always runs in /srv/agent-home.")).toBeTruthy(),
    );

    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      harness: "acp",
      agentId: "demo",
      workspacePath: "/srv/agent-home",
      prompt: "build it",
    });
  });

  it("offers an ACP agent's stored thinking levels and starts with the one picked", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [{ id: "default", name: "Default", description: null }],
        efforts: ["low", "high"],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // This device may not probe: the levels come from the daemon's stored
    // result, and the listed model names none of its own.
    mock.harness.probeErrors = { demo: "admin scope required" };
    applyCatalog(
      native("acp", [listed("agent-main", "Main", true), listed("demo-model", "Demo")], "demo"),
    );

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));

    await openModelPanel();
    // No "Default" level; the agent named no default level, so none is chosen.
    expect(levelButtons().map((level) => level.textContent)).toEqual(["Low", "High"]);
    expect(levelButtons().some((level) => level.getAttribute("aria-pressed") === "true")).toBe(
      false,
    );
    const high = levelButtons().find((level) => level.textContent === "High");
    if (!high) throw new Error("High is offered");
    fireEvent.click(high);
    // A level applies at once and leaves the panel open.
    await waitFor(() => expect(modelTrigger().textContent).toContain("High"));
    expect(modelPanel()).not.toBeNull();
    await closeModelPanel();

    fireEvent.change(textarea(), { target: { value: "think it through" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      harness: "acp",
      agentId: "demo",
      reasoningEffort: "high",
    });
  });

  it("can start with an agent level that is literally named default", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [{ id: "default", name: "Default", description: null }],
        efforts: ["default", "high"],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    mock.harness.probeErrors = { demo: "admin scope required" };
    applyCatalog(native("acp", [listed("agent-main", "Main", true)], "demo"));

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));

    await openModelPanel();
    // The only "Default" is the agent's own level, not a placeholder.
    const levels = levelButtons();
    expect(levels.map((level) => level.textContent)).toEqual(["Default", "High"]);
    const level = levels[0];
    if (!level) throw new Error("the agent's level is listed");
    fireEvent.click(level);
    await waitFor(() => expect(levelButtons()[0]?.getAttribute("aria-pressed")).toBe("true"));
    expect(levelButtons()[1]?.getAttribute("aria-pressed")).toBe("false");
    await closeModelPanel();

    fireEvent.change(textarea(), { target: { value: "use the default level" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      harness: "acp",
      reasoningEffort: "default",
    });
  });

  it("prefers a fresh probe's thinking levels over the stored ones", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        efforts: ["low"],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [],
        efforts: ["minimal", "max"],
        error: null,
      },
    };
    applyCatalog(native("acp", [listed("agent-main", "Main", true)], "demo"));

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));

    await openModelPanel();
    expect(levelButtons().map((level) => level.textContent)).toEqual(["Minimal", "Max"]);
  });

  it("shows no levels for a concrete ACP model, or when a fresh probe found none", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [],
        efforts: ["low", "high"],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // The device may not probe, so the stored levels describe the default.
    mock.harness.probeErrors = { demo: "admin scope required" };
    applyCatalog(
      native("acp", [listed("agent-main", "Main", true), listed("demo-model", "Demo")], "demo"),
    );

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    await openModelPanel();
    expect(levelButtons().map((level) => level.textContent)).toEqual(["Low", "High"]);

    // The probe described the model it opened on only; another shows none.
    await pickRow("Demo");
    await waitFor(() => expect(modelValue()).toBe("demo-model"));
    await openModelPanel();
    expect(effortGroup()).toBeNull();
    expect(screen.getByText("This model has no reasoning levels.")).toBeTruthy();

    // A probe that ran and found no level beats the stored list.
    cleanup();
    mock.harness.probeErrors = {};
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [{ id: "demo-model", name: "Demo" }],
        modes: [],
        efforts: [],
        error: null,
      },
    };
    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await pickRow("Main", "Demo agent");
    await waitFor(() => expect(modelValue()).toBe("agent-main"));
    expect(providerShown()).toBe("Demo agent");
    await openModelPanel();
    expect(effortGroup()).toBeNull();
  });

  it("shows no effort note for a model with no effort control", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    applyCatalog(
      native("claude_code", [
        listed("model-r", "Model R", true),
        { ...listed("plain", "Plain"), effort_unsupported: true },
      ]),
    );

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-r"));
    await chooseModel("plain");
    await waitFor(() => expect(modelValue()).toBe("plain"));
    await openModelPanel();
    expect(effortGroup()).toBeNull();
    await closeModelPanel();
    expect(screen.queryByText("Effort")).toBeNull();
  });

  it("does not start the draft that took the pressed one's place", async () => {
    mock.createThread.mockResolvedValue(true);
    writeNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE, "for alpha");
    writeNewThreadDraft("host_b", DEFAULT_NEW_THREAD_WORKSPACE, "for beta");
    flushDrafts();
    mock.state.hosts = { host_a: host("host_a", "alpha") };
    mock.state.localHostId = "host_a";
    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().value).toBe("for alpha"));
    const start = () => screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    fireEvent.pointerDown(start());
    mock.state.hosts = { host_b: host("host_b", "beta") };
    mock.state.localHostId = "host_b";
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(textarea().value).toBe("for beta"));
    await waitFor(() => expect(start().disabled).toBe(false));
    mock.pushToast.mockClear();
    fireEvent.click(start(), { detail: 1 });
    // Said at once, and nothing is on its way: Start is still there to press.
    expect(mock.pushToast).toHaveBeenCalledTimes(1);
    expect(start().disabled).toBe(false);
    fireEvent.click(start());
    await waitFor(() => expect(mock.createThread).toHaveBeenCalled());
    expect(mock.createThread.mock.calls.map(([input]) => input.prompt)).toEqual(["for beta"]);
  });

  it("starts on the visible host and folder and clears the submitted draft", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));

    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      host: "host_a",
      workspacePath: DEFAULT_NEW_THREAD_WORKSPACE,
      prompt: "build it",
      chat: false,
      worktree: null,
      fromDraft: true,
    });
    await waitFor(() =>
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe(""),
    );
  });

  describe("New thread in group (ADR-145)", () => {
    const launch = { id: "g1", name: "Launch", named_at: "2026-12-13T08:00:00.000Z" };
    const groupsSwitch = mock.state as unknown as { threadGroups?: boolean | null };
    afterEach(() => {
      delete groupsSwitch.threadGroups;
    });

    async function startDraft(): Promise<void> {
      mock.createThread.mockResolvedValue(true);
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      fireEvent.change(textarea(), { target: { value: "plan the launch" } });
    }

    it("starts a draft carried from another computer in its group", async () => {
      groupsSwitch.threadGroups = true;
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: DEFAULT_NEW_THREAD_WORKSPACE,
        group: launch,
      } as typeof mock.state.ui.newThreadPreset;
      await startDraft();
      expect(screen.getByText("Joins Launch")).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ group: launch });
    });

    it("starts outside the group on a computer with groups off, and says so", async () => {
      groupsSwitch.threadGroups = false;
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: DEFAULT_NEW_THREAD_WORKSPACE,
        groupSkipped: launch,
      } as typeof mock.state.ui.newThreadPreset;
      await startDraft();
      expect(
        screen.getByText("Starts outside Launch. This computer has thread groups off."),
      ).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).not.toHaveProperty("group");
    });

    /** A project draft in Launch; "or start without a project", then Start. */
    async function startWithoutProject(optOut: boolean): Promise<void> {
      groupsSwitch.threadGroups = true;
      mock.createThread.mockResolvedValue(true);
      // Whichever way the draft moves, the store shows the one it opens.
      mock.openNewThread.mockImplementation((next?: typeof mock.state.ui.newThreadPreset) => {
        if (next) mock.state.ui.newThreadPreset = next;
        return true;
      });
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: DEFAULT_NEW_THREAD_WORKSPACE,
        group: launch,
      } as typeof mock.state.ui.newThreadPreset;
      const view = render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      expect(screen.getByText("Joins Launch")).toBeTruthy();
      if (optOut) {
        fireEvent.click(screen.getByRole("button", { name: "Start it outside the group" }));
        expect(screen.queryByText("Joins Launch")).toBeNull();
      }
      fireEvent.click(screen.getByRole("button", { name: "or start without a project" }));
      view.rerender(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      fireEvent.change(textarea(), { target: { value: "plan the launch" } });
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    }

    it("keeps the group when the draft starts without a project", async () => {
      await startWithoutProject(false);
      expect(mock.openNewThreadOn).toHaveBeenCalledWith(
        { machine: "local", host: "host_a" },
        { group: launch },
      );
      expect(screen.getByText("Joins Launch")).toBeTruthy();
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        chat: true,
        group: launch,
      });
    });

    it("stays out of the group the person took it out of, without a project too", async () => {
      await startWithoutProject(true);
      expect(mock.openNewThreadOn).toHaveBeenCalledWith({ machine: "local", host: "host_a" }, {});
      expect(screen.queryByText("Joins Launch")).toBeNull();
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ chat: true });
      expect(mock.createThread.mock.calls[0]?.[0]).not.toHaveProperty("group");
    });
    /**
     * A project draft in Launch; "Add project…" in the heading's picker, the
     * dialog adds a folder on this computer and closes (what
     * `closeAddProject` runs, tested on the store), then Start.
     */
    async function startInAddedProject(optOut: boolean): Promise<void> {
      groupsSwitch.threadGroups = true;
      mock.createThread.mockResolvedValue(true);
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: DEFAULT_NEW_THREAD_WORKSPACE,
        group: launch,
      } as typeof mock.state.ui.newThreadPreset;
      const view = render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      expect(screen.getByText("Joins Launch")).toBeTruthy();
      if (optOut) {
        fireEvent.click(screen.getByRole("button", { name: "Start it outside the group" }));
        expect(screen.queryByText("Joins Launch")).toBeNull();
      }
      const picker = screen.getByRole("button", { name: /Change project/ });
      await act(async () => {
        fireEvent.pointerDown(picker);
        fireEvent.click(picker);
      });
      fireEvent.click(await screen.findByText("Add project…"));
      // The draft closes under the dialog; the add continues it later.
      mock.state.ui.newThreadOpen = false;
      const waiting = pendingAdd();
      if (!waiting) throw new Error("Add project… did not wait for an add");
      clearPendingAdd(waiting);
      waiting.continueInto({ host: "host_a", workspace: "/work/new", machine: "local" });
      mock.state.ui.newThreadOpen = true;
      view.rerender(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      fireEvent.change(textarea(), { target: { value: "plan the launch" } });
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    }

    it("keeps the group when the draft continues into a project Add project… added", async () => {
      await startInAddedProject(false);
      expect(mock.openNewThreadOn).toHaveBeenCalledWith(
        { machine: "local", host: "host_a", workspace: "/work/new" },
        { group: launch },
      );
      expect(screen.getByText("Joins Launch")).toBeTruthy();
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        workspacePath: "/work/new",
        group: launch,
      });
    });

    it("stays out of the group the person took it out of, through Add project… too", async () => {
      await startInAddedProject(true);
      expect(mock.openNewThreadOn).toHaveBeenCalledWith(
        { machine: "local", host: "host_a", workspace: "/work/new" },
        {},
      );
      expect(screen.queryByText("Joins Launch")).toBeNull();
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ workspacePath: "/work/new" });
      expect(mock.createThread.mock.calls[0]?.[0]).not.toHaveProperty("group");
    });
  });

  it("names a renamed computer's own host after it, and starts on the host's own id", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.machines = { local: { name: "Big box", named: true } };

    render(<NewThreadView />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: Big box" })).toBeTruthy());
    expect(screen.queryByRole("button", { name: "Host: atlas" })).toBeNull();

    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    // The name is only a label: the host id is the host name's.
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ host: "host_a" });
  });

  it("leaves the attachments of a draft opened for another project while a start ran", async () => {
    let finish: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    const startedTray = mock.trayKey;

    // Another project's draft opens while the slow start runs.
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/srv/other" };
    view.rerender(<NewThreadView />);
    expect(mock.trayKey).not.toBe(startedTray);

    await act(async () => finish(true));
    await waitFor(() =>
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe(""),
    );
    // Only the tray the start came from is touched.
    expect(mock.discarded.map((entry) => entry.key)).toEqual([startedTray]);
  });

  it("starts on the computer that comes to the front while a start still waits for another", async () => {
    let finish: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementationOnce(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "for the first" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(screen.getByRole("button", { name: "Starting…" })).toBeTruthy();

    mock.state.hosts = { host_b: host("host_b", "nova") };
    mock.state.localHostId = "host_b";
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "for the second" } });
    const start = screen.getByRole<HTMLButtonElement>("button", { name: "Start" });
    await waitFor(() => expect(start.disabled).toBe(false));

    // The first one's start ends: nothing of it is this box's.
    await act(async () => finish(true));
    expect(textarea().value).toBe("for the second");
    fireEvent.click(start);
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
    expect(mock.createThread.mock.calls[1]?.[0]).toMatchObject({ host: "host_b" });
  });

  it("takes only the files it sent out of the draft, keeping ones added while it ran", async () => {
    let finish: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    const sent = { id: "ab".repeat(32), name: "a.png", mime: "image/png", size: 4, local_path: "" };
    const later = {
      id: "cd".repeat(32),
      name: "b.png",
      mime: "image/png",
      size: 4,
      local_path: "",
    };
    mock.attachments.attachments = [sent];
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ attachments: [sent] });

    // A file is pasted while the start is still out.
    mock.attachments.attachments = [sent, later];
    await act(async () => finish(true));

    await waitFor(() => expect(mock.discarded).toHaveLength(1));
    // The chip it sent, by its own item id; the one pasted later stays.
    expect(mock.discarded[0]).toEqual({ key: mock.trayKey, keys: ["att-0"] });
  });

  it("does not start when the check finds an attached file gone", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.attachments.attachments = [
      { id: "ab".repeat(32), name: "a.png", mime: "image/png", size: 4, local_path: "" },
    ];
    let answer: (value: ReturnType<typeof mock.submissionOf> | null) => void = () => undefined;
    const prepareSubmit = vi.fn(
      () =>
        new Promise<ReturnType<typeof mock.submissionOf> | null>((resolve) => {
          answer = resolve;
        }),
    );
    mock.attachments.prepareSubmit = prepareSubmit;
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(prepareSubmit).toHaveBeenCalledTimes(1));
    // A second press while the check is out does not start a second check.
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    expect(prepareSubmit).toHaveBeenCalledTimes(1);

    await act(async () => answer(null));
    expect(mock.createThread).not.toHaveBeenCalled();
    expect(mock.discarded).toEqual([]);
  });

  it.each([false, true])(
    "starts nothing on another computer that answers while the files are checked (background: %s)",
    async (background) => {
      let answer: (value: ReturnType<typeof mock.submissionOf> | null) => void = () => undefined;
      const prepareSubmit = vi.fn(
        () =>
          new Promise<ReturnType<typeof mock.submissionOf> | null>((resolve) => {
            answer = resolve;
          }),
      );
      mock.attachments.prepareSubmit = prepareSubmit;
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      let owner = "journal:start_first";
      setKeptHosts({
        ofThread: () => null,
        ofComputer: () => owner,
        ofClient: () => owner,
        front: () => "local",
        countOf: () => 0,
        hasThread: () => false,
        mayTake: () => true,
        remember: () => undefined,
      });

      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      fireEvent.change(textarea(), { target: { value: "for the first one" } });
      const keys = { key: "Enter", code: "Enter", ctrlKey: true, altKey: background };
      fireEvent.keyDown(textarea(), keys);
      await waitFor(() => expect(prepareSubmit).toHaveBeenCalledTimes(1));

      // The same host name, and another daemon.
      owner = "journal:start_second";
      await act(async () => answer(mock.submissionOf([])));
      expect(mock.createThread).not.toHaveBeenCalled();
      expect(textarea().value).toBe("for the first one");
      resetKeptHostsForTests();
    },
  );

  it("keeps Start disabled while a start is in flight, even when hosts or harnesses refresh", async () => {
    let finish: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));

    // hosts_changed and a harness versions reply arrive as new objects.
    mock.state.hosts = { host_a: { ...host("host_a", "atlas") } };
    mock.harness.rows = [{ harness: "claude_code", installed: "1.0.0" }];
    mock.harness.loaded = true;
    view.rerender(<NewThreadView />);

    const send = screen.getByRole("button", { name: "Starting…" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true });
    fireEvent.click(send);
    expect(mock.createThread).toHaveBeenCalledTimes(1);

    await act(async () => finish(true));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Starting…" })).toBeNull());
  });

  it("keeps Start busy across a close and reopen, and asks again with the same start id", async () => {
    let finish: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ startId: "start-1" });
    expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)?.startId).toBe("start-1");

    // Close the draft while the start runs, then open it again.
    mock.state.ui.newThreadOpen = false;
    view.rerender(<NewThreadView />);
    mock.state.ui.newThreadOpen = true;
    view.rerender(<NewThreadView />);

    // Still the same start: Start is busy, and the start is asked for again
    // under its own id, never a new one.
    const send = await screen.findByRole("button", { name: "Starting…" });
    expect((send as HTMLButtonElement).disabled).toBe(true);
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
    fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true });
    fireEvent.click(send);
    expect(mock.createThread).toHaveBeenCalledTimes(2);
    for (const [input] of mock.createThread.mock.calls) {
      expect(input).toMatchObject({ startId: "start-1", prompt: "build it" });
    }

    await act(async () => finish(true));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Starting…" })).toBeNull());
    expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBeNull();
  });

  it("takes no Start by key before the computer's first answer, as the button is off then", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    const client = mock.client as { history?: string };
    client.history = "";
    try {
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      fireEvent.change(textarea(), { target: { value: "too early" } });
      fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true });
      await act(async () => undefined);
      expect(mock.createThread).not.toHaveBeenCalled();
      expect(textarea().value).toBe("too early");
      client.history = "run_1:";
      fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    } finally {
      delete client.history;
    }
  });

  it("shows a start saved before a reload, and sends it again only on Start", async () => {
    mock.createThread.mockResolvedValue(true);
    writeNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE, "saved prompt");
    flushDrafts();
    writePendingDraftStart({
      startId: "start-before-reload",
      input: {
        host: "host_a",
        harness: "claude_code",
        workspacePath: DEFAULT_NEW_THREAD_WORKSPACE,
        model: "default",
        prompt: "saved prompt",
        runtimeMode: "full_access",
        attachments: [
          { id: "ab".repeat(32), name: "a.png", mime: "image/png", size: 4, local_path: "" },
        ],
      },
      submission: {
        host: "host_a",
        workspace: DEFAULT_NEW_THREAD_WORKSPACE,
        text: "saved prompt",
        slotWorkspace: DEFAULT_NEW_THREAD_WORKSPACE,
        revision: null,
      },
      attachmentKeys: ["att-saved"],
      at: Date.now(),
      sentTo: "run_before_reload",
    });
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    // A chip added since then failed: it gates a fresh start, not the
    // saved one, which is sent again exactly as it was saved.
    mock.attachments.failed = true;
    mock.attachments.blockedReason = "Retry or remove the failed attachment.";

    render(<NewThreadView />);

    // Opening the draft only shows the saved start; it never jumps away.
    await screen.findByText(/An earlier start here may still be running: “saved prompt”/);
    expect(
      (screen.getByRole("button", { name: "Permissions: Full access" }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);
    expect(mock.createThread).not.toHaveBeenCalled();
    expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)?.startId).toBe(
      "start-before-reload",
    );

    const check = screen.getByRole("button", { name: "Check on the earlier start" });
    expect((check as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(check);

    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      startId: "start-before-reload",
      sentTo: "run_before_reload",
      runtimeMode: "full_access",
      prompt: "saved prompt",
      fromDraft: true,
    });
    await waitFor(() =>
      expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBeNull(),
    );
    // The saved start's own files leave the draft it was saved from.
    expect(mock.discarded).toEqual([
      {
        key: newThreadTrayKey("host_a", DEFAULT_NEW_THREAD_WORKSPACE),
        keys: ["att-saved"],
      },
    ]);
  });

  it("sends no start id to a daemon that cannot take one", async () => {
    mock.startIds = false;
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).not.toHaveProperty("startId");
    expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBeNull();
  });

  it("starts with the provider and model selected in Settings", async () => {
    await ensureNamespaces(["settings"]);
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex"] },
    };
    mock.state.localHostId = "host_a";
    const settings = render(<DefaultModelSettings />);
    const button = screen.getByRole("button", { name: /Default model: Automatic/ });
    fireEvent.pointerDown(button, { button: 0, pointerType: "mouse" });
    fireEvent.click(button);
    fireEvent.click(await screen.findByRole("option", { name: /model-d/ }));
    await waitFor(() => expect(button.textContent).toContain("model-d"));
    settings.unmount();

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-d"));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      harness: "codex",
      model: "model-d",
      reasoningEffort: null,
    });
  });

  it("waits for the preferred catalog, falls back and respects a manual pick on refresh", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex"] },
    };
    mock.state.localHostId = "host_a";
    setDefaultModel(computer, "primary", { provider: "codex", model: "model-d" });
    setDefaultModel(computer, "fallback", { provider: "claude_code", model: "model-a" });
    resetModelStoreForTests({
      catalogs: {
        claude_code: CLAUDE,
        codex: { ...CODEX, models: [], status: "detecting", revision: 1 },
      },
      loaded: true,
    });
    render(<NewThreadView />);
    fireEvent.change(textarea(), { target: { value: "work" } });
    expect(modelValue()).toBe("");
    expect(screen.getByRole("button", { name: "Start" }).hasAttribute("disabled")).toBe(true);
    act(() => {
      applyCatalog({ ...CODEX, models: [], status: "unavailable", revision: 2 });
    });
    await waitFor(() => expect(modelValue()).toBe("model-a"));
    await chooseModel("model-r");
    await closeModelPanel();
    act(() => {
      applyCatalog({ ...CODEX, revision: 3 });
    });
    expect(modelValue()).toBe("model-r");
  });

  it("saves a project override from the picker without changing other folders", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    const project = { host: "host_a", path: "/api", git: true, id: "prj_api", name: "api" };
    mock.projects = [project];
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/api" };
    setDefaultModel(computer, "primary", { provider: "claude_code", model: "model-r" });
    const draft = render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-r"));
    await chooseModel("model-a");
    await openModelPanel();
    fireEvent.click(screen.getByRole("button", { name: "Set as default for api" }));
    await closeModelPanel();
    draft.unmount();
    const reopened = render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-a"));
    reopened.unmount();
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/other" };
    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-r"));
  });

  it("starts on the harness's own default model and lists what it detected", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-c"));
    // The dialog never probes on open: the list is the daemon's cache.
    expect(mock.request).not.toHaveBeenCalledWith(
      expect.objectContaining({ type: "list_harness_models" }),
      expect.anything(),
    );
    const options = await modelChoicesShown();
    // No "Default" placeholder row: the harness's default model is chosen.
    expect(options).toHaveLength(2);
    expect(options[0]).toContain("Model C");
    expect(options[1]).toBe("model-d");
  });

  it("sends neither the shown default model nor its level until the person picks", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];
    resetModelStoreForTests({
      catalogs: {
        codex: native("codex", [
          {
            ...listed("model-c", "Model C", true),
            efforts: ["low", "high"],
            default_effort: "low",
          },
          { ...listed("model-d"), efforts: ["low", "high"] },
        ]),
      },
      loaded: true,
    });

    render(<NewThreadView />);
    // The draft shows what Codex reports as its defaults...
    await waitFor(() => expect(modelValue()).toBe("model-c"));
    expect(modelTrigger().textContent).toContain("Low");
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    // ...but sends neither, so Codex resolves its own config.toml at start.
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      model: "default",
      reasoningEffort: null,
    });
  });

  it("leaves an untouched model to a harness that names no default", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["opencode"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "opencode", installed: "1.0.0" }];
    // OpenCode's global config names no model (a workspace one may): the
    // list marks none, so the draft shows its first.
    resetModelStoreForTests({
      catalogs: { opencode: native("opencode", [listed("provider/a"), listed("provider/b")]) },
      loaded: true,
    });

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("provider/a"));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    // Not pinned to provider/a: OpenCode resolves its own (workspace) config.
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ model: "default" });
  });

  it("sends a proxy catalogue's shown model, which has no config behind it", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];
    resetModelStoreForTests({
      catalogs: {
        codex: {
          ...native("codex", [listed("routed-a"), listed("routed-b")]),
          source: { kind: "proxy", profile_id: "proxy_a" },
        },
      },
      loaded: true,
    });

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("routed-a"));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ model: "routed-a" });
  });

  it("sends the model and level the person picked, even the shown defaults", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];
    resetModelStoreForTests({
      catalogs: {
        codex: native("codex", [
          {
            ...listed("model-c", "Model C", true),
            efforts: ["low", "high"],
            default_effort: "low",
          },
        ]),
      },
      loaded: true,
    });

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-c"));
    await pickRow("Model C");
    await openModelPanel();
    const low = levelButtons().find((level) => level.textContent === "Low");
    if (!low) throw new Error("Low is offered");
    fireEvent.click(low);
    await closeModelPanel();
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      model: "model-c",
      reasoningEffort: "low",
    });
  });

  it("starts an agent that names no models with the model it picks", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // Its probe already ran (as stored) and listed no models.
    mock.harness.probeErrors = { demo: "admin scope required" };
    applyCatalog(native("acp", [], "demo"));

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await browse("Demo agent");
    // No row stands in for a model: the agent is chosen as it is.
    expect(modelRows()).toHaveLength(0);
    expect(screen.getByText("Demo agent names no models and picks its own.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Use Demo agent" }));
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    expect(modelTrigger().textContent).toContain("Agent picks the model");

    fireEvent.change(textarea(), { target: { value: "build it" } });
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    await waitFor(() => expect(start.disabled).toBe(false));
    fireEvent.click(start);
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      harness: "acp",
      agentId: "demo",
      model: "default",
    });
  });

  it("keeps an agent whose probe failed recoverable, not agent-managed", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];
    // The agent's handshake failed and nothing was ever listed.
    mock.harness.probes = {
      demo: {
        id: "demo",
        installed: true,
        version: null,
        models: [],
        modes: [],
        error: "the agent did not answer",
      },
    };
    applyCatalog({
      ...native("acp", [], "demo"),
      status: "error",
      error: "the agent did not answer",
    });

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    await browse("Demo agent");
    // Not "picks its own": the search (to type an id) and Refresh stay.
    expect(screen.queryByText(/names no models and picks its own/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Use Demo agent" })).toBeNull();
    expect(screen.getByRole("combobox", { name: /Search Demo agent models/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Refresh Demo agent models" })).toBeTruthy();
  });

  it("keeps Start disabled with an empty model until one is chosen", async () => {
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });

    // Nothing detected yet: no model is filled in on the person's behalf.
    expect(modelValue()).toBe("");
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    expect(start.getAttribute("aria-description")).toBe("Choose a model first.");

    await chooseModel("my-model");
    await waitFor(() => expect(start.disabled).toBe(false));
    fireEvent.click(start);
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ model: "my-model" });
  });

  it("keeps the chosen model when the host already bound is picked again", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-c"));
    await chooseModel("model-d");

    // Picking the row that is already selected must change nothing.
    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: atlas" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /atlas/ }));

    await waitFor(() => expect(modelValue()).toBe("model-d"));
  });

  it("takes the new harness's model with it when the harness changes", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "codex", installed: "0.171.0" },
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(modelValue()).toBe("model-r"));
    await chooseModel("model-a");
    await waitFor(() => expect(modelValue()).toBe("model-a"));

    // Claude Code's model means nothing to Codex: its tab marks no row, and
    // browsing it changes nothing.
    await browse("Codex");
    expect(modelRows().map(rowText)).toEqual(["Model C", "model-d"]);
    expect(modelRows().filter((row) => row.hasAttribute("data-current"))).toEqual([]);
    expect(providerShown()).toBe("Claude Code");
    expect(modelValue()).toBe("model-a");

    // Its own default model is picked with it.
    await pickRow("Model C");
    await waitFor(() => expect(providerShown()).toBe("Codex"));
    expect(modelValue()).toBe("model-c");
    expect(
      screen.getByRole("option", { name: /Model C/, selected: true }).hasAttribute("data-current"),
    ).toBe(true);
  });

  it("keeps a non-first harness and its typed model when the bound host is picked again", async () => {
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["claude_code", "codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [
      { harness: "claude_code", installed: "2.1.329" },
      { harness: "codex", installed: "0.171.0" },
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Claude Code"));
    // Typed into Codex's tab: Codex and the typed id are chosen together.
    await chooseModel("gpt-6.2-astra", "Codex");
    await waitFor(() => expect(providerShown()).toBe("Codex"));
    expect(modelValue()).toBe("gpt-6.2-astra");

    // Picking the host that is already bound changes nothing, even though its
    // first detected harness is Claude Code.
    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: atlas" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /atlas/ }));

    await waitFor(() => expect(providerShown()).toBe("Codex"));
    expect(modelValue()).toBe("gpt-6.2-astra");
  });

  it("adopts a detected list that arrives after the dialog opened", async () => {
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(modelValue()).toBe("");

    act(() => applyCatalog({ ...CODEX, revision: 20 }));
    await waitFor(() => expect(modelValue()).toBe("model-c"));
  });

  it("never overwrites a model the person typed when the list arrives", async () => {
    resetModelStoreForTests({ catalogs: {}, loaded: true });
    mock.state.hosts = {
      host_a: { ...host("host_a", "atlas"), harnesses: ["codex"] },
    };
    mock.state.localHostId = "host_a";
    mock.harness.loaded = true;
    mock.harness.rows = [{ harness: "codex", installed: "0.171.0" }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    await chooseModel("my-own-model");

    act(() => applyCatalog({ ...CODEX, revision: 20 }));
    await waitFor(() => expect(modelValue()).toBe("my-own-model"));
  });
  it("offers Local or New worktree only for a git project on the bound host", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.home = "/home/you";
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "~/code" };

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(workspaceTrigger()).toBeNull();

    // A folder that is not a repository has no worktree to make.
    mock.projects = [{ host: "host_a", path: "/home/you/code", git: false }];
    view.rerender(<NewThreadView />);
    expect(workspaceTrigger()).toBeNull();
    expect(screen.getByText("Runs in ~/code.")).toBeTruthy();

    mock.projects = [{ host: "host_a", path: "/home/you/code", git: true }];
    view.rerender(<NewThreadView />);
    expect(workspaceTrigger()).toBeTruthy();

    // A project on another machine is not this thread's.
    mock.projects = [{ host: "host_b", path: "/home/you/code", git: true }];
    view.rerender(<NewThreadView />);
    expect(workspaceTrigger()).toBeNull();
  });

  it("starts a new worktree from origin by default, with a daemon-named branch", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    // Local is the default: the thread runs in the project's own checkout,
    // which needs no sentence spelling out its path.
    expect(screen.queryByText(/Works in your checkout/)).toBeNull();
    await chooseWorktree();
    // No branch field: the daemon names the worktree's branch.
    expect(screen.queryByRole("textbox", { name: /branch/i })).toBeNull();
    const origin = screen.getByRole("switch", {
      name: "Start the worktree from the remote's default branch",
    });
    expect(origin.getAttribute("aria-checked")).toBe("true");
    // The hint belongs to the switch: focusing it describes it, and its
    // name stays its own.
    act(() => origin.focus());
    await waitFor(() => expect(origin.getAttribute("aria-describedby")).toBeTruthy());
    const hint = document.getElementById(origin.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toContain("Fetches the remote first");
    expect(origin.getAttribute("aria-labelledby")).toBeNull();
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));

    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      workspacePath: DEFAULT_NEW_THREAD_WORKSPACE,
      worktree: true,
      startFromOrigin: true,
    });
  });

  it("starts on a pull request in a worktree, unless the person takes it out", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
      number: 7,
      headSha: "abc1234",
      title: "Fix the widget",
    };
    const preset = {
      host: "host_a",
      workspace: DEFAULT_NEW_THREAD_WORKSPACE,
      carry: { text: "", pull },
    };
    mock.state.ui.newThreadPreset = preset;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.getByText("Starts on #7, Fix the widget")).toBeTruthy();
    // Where it runs is not a choice: always its own worktree, at that commit.
    expect(screen.queryByRole("switch", { name: /remote's default branch/ })).toBeNull();
    expect(screen.queryByText("Local")).toBeNull();
    fireEvent.change(textarea(), { target: { value: "review it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      worktree: true,
      startFromOrigin: false,
      pull,
    });

    // The start took the draft, and the pull request with it.
    cleanup();
    mock.createThread.mockClear();
    mock.state.ui.newThreadPreset = { ...preset };
    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Start without this pull request" }));
    expect(screen.queryByText("Starts on #7, Fix the widget")).toBeNull();
    fireEvent.change(textarea(), { target: { value: "something else" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ worktree: null });
    expect(mock.createThread.mock.calls[0]?.[0]).not.toHaveProperty("pull");
  });

  describe("a draft's pull request (ADR-266)", () => {
    const pull = {
      repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
      number: 7,
      headSha: "abc1234",
      title: "Fix the widget",
    } as const;
    const folder = DEFAULT_NEW_THREAD_WORKSPACE;
    const note = () => screen.queryByText("Starts on #7, Fix the widget");
    const stored = () => readNewThreadDraftEntry("host_a", folder);
    const startSent = async () => {
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      return mock.createThread.mock.calls[0]?.[0];
    };
    /** The view as a phone turned to landscape, a reopened draft or a reload mounts it. */
    const show = async () => {
      cleanup();
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
    };
    /** Presses **Work on this PR**. */
    const work = async () => {
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: folder,
        carry: { text: "Look at this pull request.", pull },
      } as never;
      await show();
      expect(note()).toBeTruthy();
    };

    beforeEach(() => {
      mock.client.prActions = true;
      mock.createThread.mockResolvedValue(true);
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.projects = [{ host: "host_a", path: folder, git: true }];
    });
    afterEach(() => {
      mock.client.prActions = true;
    });

    it("is there with the project's next ordinary New thread, as the words about it are", async () => {
      await work();
      flushDrafts();
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: folder };
      await show();
      expect(textarea().value).toBe("Look at this pull request.");
      expect(note()).toBeTruthy();
      expect(await startSent()).toMatchObject({ pull, worktree: true });
    });

    it("stays when the words are deleted, and stays out once the person took it out", async () => {
      await work();
      fireEvent.change(textarea(), { target: { value: "" } });
      await show();
      expect(textarea().value, "a view mounted again brings no words back").toBe("");
      expect(note()).toBeTruthy();

      fireEvent.click(screen.getByRole("button", { name: "Start without this pull request" }));
      // The same draft in the other layout, then a copy of it that was parked.
      await show();
      expect(note()).toBeNull();
      expect(stored().pull).toBeUndefined();
      fireEvent.change(textarea(), { target: { value: "something else" } });
      const sent = await startSent();
      expect(sent).not.toHaveProperty("pull");
      expect(sent).toMatchObject({ worktree: null });
    });

    it("belongs to its project's draft, not to the one chosen next", async () => {
      const view = render(<NewThreadView />);
      view.unmount();
      await work();
      cleanup();
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/other" };
      await show();
      expect(note()).toBeNull();
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: folder };
      await show();
      expect(note()).toBeTruthy();
    });

    it("is kept when a share's words or a stashed prompt come in", async () => {
      await work();
      await act(async () => void shareWords("https://x.dev"));
      expect(stored()).toMatchObject({
        text: "Look at this pull request.\n\nhttps://x.dev",
        pull,
      });
      // Set aside as one, the draft is an ordinary one until it comes back.
      const stash = () =>
        act(async () => {
          fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
        });
      await stash();
      expect(textarea().value).toBe("");
      expect(note()).toBeNull();
      expect(readStashes(stashKey("new-thread", "host_a", folder))[0]?.pull).toEqual(pull);
      await stash();
      expect(textarea().value).toContain("https://x.dev");
      expect(note()).toBeTruthy();
    });

    it("comes back with a prompt whose start in the background was refused", async () => {
      await work();
      let finish: (started: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise((resolve) => {
            finish = resolve;
          }),
      );
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ pull });
      // The next task goes where this one did, and never quietly to the checkout.
      expect(textarea().value).toBe("");
      expect(note()).toBeTruthy();
      await act(async () => finish(false));
      expect(textarea().value).toBe("Look at this pull request.");
      expect(stored()).toMatchObject({ text: "Look at this pull request.", pull });
    });

    describe("where another draft is already", () => {
      const other = {
        repo: { forge: "github", base_url: "https://github.com", owner: "acme", repo: "widget" },
        number: 8,
        headSha: "def5678",
        title: "Paint the widget",
      } as const;
      const key = stashKey("new-thread", "host_a", folder);
      const mine = "My own instructions for 7.";
      /** Presses **Work on this PR** on #8, or moves a draft about it here. */
      const bring = async (patch: { aside?: true; pull?: PullRequestStart | undefined } = {}) => {
        flushDrafts();
        const { aside, ...rest } = patch;
        mock.state.ui.newThreadPreset = {
          host: "host_a",
          workspace: folder,
          carry: { text: "Look at 8.", pull: other, ...rest },
          ...(aside ? { aside } : {}),
        } as never;
        await show();
      };
      const toastTitles = () => mock.pushToast.mock.calls.map(([toast]) => toast.title);

      it("keeps that one whole when a draft moves here", async () => {
        writeNewThreadDraft("host_a", folder, mine, { pull });
        await bring();
        expect(stored()).toMatchObject({ text: mine, pull });
        expect(toastTitles()).toEqual([expect.stringContaining("yours stayed on the other")]);
        await show();
        expect(await startSent()).toMatchObject({ prompt: mine, pull });
      });

      it("keeps a pull request without words, too, and a draft without a pull request", async () => {
        writeNewThreadDraft("host_a", folder, "", { pull });
        await bring();
        expect(stored()).toMatchObject({ text: "", pull });
        await bring({ pull: undefined });
        expect(stored()).toMatchObject({ text: "", pull });
        writeNewThreadDraft("host_a", folder, "words of its own", {});
        await bring();
        expect(stored().text).toBe("words of its own");
        expect(stored().pull).toBeUndefined();
      });

      it("puts that one aside for the pull request the person chose, and brings it back", async () => {
        writeNewThreadDraft("host_a", folder, mine, { pull, pickedMode: "plan" });
        await bring({ aside: true });
        expect(stored()).toMatchObject({ text: "Look at 8.", pull: other });
        expect(stored().pickedMode).toBeUndefined();
        expect(readStashes(key)).toMatchObject([{ text: mine, pull, pickedMode: "plan" }]);
        expect(toastTitles()).toEqual([expect.stringContaining("is in the stash")]);
        // The same draft, mounted again: nothing moves twice.
        await show();
        expect(readStashes(key)).toHaveLength(1);
        expect(await startSent()).toMatchObject({ prompt: "Look at 8.", pull: other });
        await waitFor(() => expect(textarea().value).toBe(""));
        fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
        expect(stored()).toMatchObject({ text: mine, pull });
      });

      it("leaves the words for the same pull request at the same commit", async () => {
        writeNewThreadDraft("host_a", folder, mine, { pull });
        await bring({ aside: true, pull });
        expect(stored()).toMatchObject({ text: mine, pull });
        expect(readStashes(key)).toEqual([]);
        await bring({ aside: true, pull: { ...pull, headSha: "fff0000" } });
        expect(stored().pull?.headSha).toBe("fff0000");
        expect(readStashes(key)).toMatchObject([{ text: mine, pull }]);
      });

      it("replaces nothing that the stash does not take", async () => {
        writeNewThreadDraft("host_a", folder, mine, { pull });
        for (let index = 0; index < MAX_STASHES; index += 1) {
          pushStash(key, { text: `kept ${index}`, attachments: [], references: [], at: index });
        }
        await bring({ aside: true });
        expect(stored()).toMatchObject({ text: mine, pull });
        expect(toastTitles()).toEqual([expect.stringContaining("couldn't be stashed")]);
      });

      it("swaps with a stashed prompt about another one", async () => {
        pushStash(key, { text: mine, pull, attachments: [], references: [], at: 1 });
        writeNewThreadDraft("host_a", folder, "", { pull: other });
        flushDrafts();
        mock.state.ui.newThreadPreset = { host: "host_a", workspace: folder };
        await show();
        fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
        expect(stored()).toMatchObject({ text: mine, pull });
        expect(readStashes(key)).toMatchObject([{ text: "", pull: other }]);
      });

      it("stashes a refused start when the draft is for another one by then", async () => {
        const preset = { host: "host_a", workspace: folder };
        mock.state.ui.newThreadPreset = { ...preset, carry: { text: "Look at 7.", pull } } as never;
        const view = render(<NewThreadView />);
        await waitFor(() => expect(textarea().value).toBe("Look at 7."));
        let finish: (started: boolean) => void = () => undefined;
        mock.createThread.mockImplementation(
          () =>
            new Promise((resolve) => {
              finish = resolve;
            }),
        );
        fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
        await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
        mock.state.ui.newThreadPreset = {
          ...preset,
          carry: { text: "", pull: other },
          aside: true,
        } as never;
        view.rerender(<NewThreadView />);
        expect(stored()).toMatchObject({ text: "", pull: other });
        await act(async () => finish(false));
        expect(stored()).toMatchObject({ text: "", pull: other });
        expect(readStashes(key).at(-1)).toMatchObject({ text: "Look at 7.", pull });
      });
    });

    it("does not start on a computer that cannot, and says how to go on", async () => {
      mock.client.prActions = false;
      await work();
      expect(screen.getByText(/too old to start on a pull request/)).toBeTruthy();
      const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
      expect(start.disabled).toBe(true);
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true });
      await act(async () => undefined);
      expect(mock.createThread).not.toHaveBeenCalled();
      fireEvent.click(screen.getByRole("button", { name: "Start without this pull request" }));
      expect(await startSent()).not.toHaveProperty("pull");
    });

    it("waits for a computer whose hosts are not known yet", async () => {
      mock.state.hosts = {};
      mock.state.localHostId = null;
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: folder,
        carry: { text: "Look at this pull request.", pull },
      } as never;
      const view = render(<NewThreadView />);
      expect(note()).toBeNull();
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      view.rerender(<NewThreadView />);
      await waitFor(() => expect(note()).toBeTruthy());
      expect(textarea().value).toBe("Look at this pull request.");
    });
  });

  it("remembers a worktree that starts from the local branch", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    await chooseWorktree();
    fireEvent.click(
      screen.getByRole("switch", { name: "Start the worktree from the remote's default branch" }),
    );
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      worktree: true,
      startFromOrigin: false,
    });

    // The next draft on this device starts with the same choice.
    view.unmount();
    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    await chooseWorktree();
    expect(
      screen
        .getByRole("switch", { name: "Start the worktree from the remote's default branch" })
        .getAttribute("aria-checked"),
    ).toBe("false");
  });

  it("never asks the remote for a local thread", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      worktree: null,
      startFromOrigin: false,
    });
  });

  it("docks the composer while a start runs and brings the heading back when it is refused", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
    );
    mock.startError = {
      code: "origin_unavailable",
      message: "could not reach the remote `origin`: offline",
      hint: null,
    };
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    const stage = () => document.querySelector(".q-draft-stage");
    expect(stage()?.hasAttribute("data-docked")).toBe(false);
    await chooseWorktree();
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    // While the start runs, the composer sits at the bottom, as the thread's will.
    await waitFor(() => expect(stage()?.hasAttribute("data-docked")).toBe(true));

    await act(async () => answer(false));
    await screen.findByRole("alert");
    expect(stage()?.hasAttribute("data-docked")).toBe(false);
    expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();
  });

  it("grows the box with its text, between two lines and about nine", async () => {
    let scroll = 20;
    const spy = vi
      .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
      .mockImplementation(() => scroll);
    try {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      expect(textarea().style.height).toBe("52px");
      scroll = 120;
      fireEvent.change(textarea(), { target: { value: "a\nb\nc\nd\ne" } });
      expect(textarea().style.height).toBe("120px");
      scroll = 900;
      fireEvent.change(textarea(), { target: { value: "a long one" } });
      expect(textarea().style.height).toBe("208px");
    } finally {
      spy.mockRestore();
    }
  });

  it("measures the box again when its width changes, and not when only its height does", async () => {
    let scroll = 20;
    let width = 700;
    let notify: () => void = () => undefined;
    const observe = vi.fn();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(callback: () => void) {
          notify = callback;
        }
        observe = observe;
        unobserve() {}
        disconnect() {}
      },
    );
    const scrollSpy = vi
      .spyOn(HTMLTextAreaElement.prototype, "scrollHeight", "get")
      .mockImplementation(() => scroll);
    const widthSpy = vi
      .spyOn(HTMLTextAreaElement.prototype, "clientWidth", "get")
      .mockImplementation(() => width);
    try {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      expect(observe).toHaveBeenCalledWith(textarea());
      expect(textarea().style.height).toBe("52px");

      // The window narrows: the same text now wraps to 110 px.
      scroll = 110;
      width = 300;
      act(() => notify());
      expect(textarea().style.height).toBe("110px");

      // Its own height change comes back as a resize with the same width.
      textarea().style.height = "77px";
      act(() => notify());
      expect(textarea().style.height).toBe("77px");
    } finally {
      scrollSpy.mockRestore();
      widthSpy.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("puts a phone's notices, files and rows in one scroll area over the box, and brings a refused start's actions into view", async () => {
    mock.createThread.mockResolvedValueOnce(false);
    mock.startError = {
      code: "origin_unavailable",
      message: "could not reach the remote `origin`: offline",
      hint: null,
    };
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    mock.phone = true;
    const scrolled: Element[] = [];
    const scroll = vi.fn(function (this: Element) {
      scrolled.push(this);
    });
    Object.defineProperty(Element.prototype, "scrollIntoView", {
      configurable: true,
      value: scroll,
    });
    try {
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      const above = screen.getByTestId("draft-above");
      const composer = screen.getByRole("group", { name: "New thread message" });
      // The box and its controls row are outside the area; the rows are in it.
      expect(above.contains(composer)).toBe(false);
      expect(above.contains(screen.getByRole("button", { name: /Local$/ }))).toBe(true);
      expect(
        above.compareDocumentPosition(composer) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();

      fireEvent.click(screen.getByRole("button", { name: /Local$/ }));
      fireEvent.change(textarea(), { target: { value: "build it" } });
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      const alert = await screen.findByRole("alert");
      expect(above.contains(alert)).toBe(true);
      const actions = within(alert).getByRole("button", { name: "Start from local branch" })
        .parentElement as Element;
      await waitFor(() => expect(scrolled).toContain(actions));
      expect(scroll).toHaveBeenCalledWith({ block: "nearest" });
    } finally {
      Reflect.deleteProperty(Element.prototype, "scrollIntoView");
    }
  });

  it("brings a refused start's actions into view on a desktop too, without taking the cursor", async () => {
    mock.createThread.mockResolvedValueOnce(false);
    mock.startError = {
      code: "origin_unavailable",
      message: "could not reach the remote `origin`: offline",
      hint: null,
    };
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    const scrolled: Element[] = [];
    const scroll = vi.fn(function (this: Element) {
      scrolled.push(this);
    });
    Object.defineProperty(Element.prototype, "scrollIntoView", {
      configurable: true,
      value: scroll,
    });
    try {
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      await chooseWorktree();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      textarea().focus();
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      const alert = await screen.findByRole("alert");
      const actions = within(alert).getByRole("button", { name: "Start from local branch" })
        .parentElement as Element;
      await waitFor(() => expect(scrolled).toContain(actions), { timeout: 2000 });
      expect(scroll).toHaveBeenCalledWith({ block: "nearest" });
      expect(alert.closest(".q-draft-stage")).toBeTruthy();
      // Scrolling moved no focus onto the notice.
      expect(alert.contains(document.activeElement)).toBe(false);
    } finally {
      Reflect.deleteProperty(Element.prototype, "scrollIntoView");
    }
  });

  it("offers the local branch when the remote cannot be reached", async () => {
    mock.createThread.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    mock.startError = {
      code: "origin_unavailable",
      message: "could not reach the remote `origin`: offline",
      hint: null,
    };
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    await chooseWorktree();
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("could not reach the remote `origin`: offline");
    // The text is still there to send again.
    expect(textarea().value).toBe("build it");

    fireEvent.click(screen.getByRole("button", { name: "Start from local branch" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
    expect(mock.createThread.mock.calls[1]?.[0]).toMatchObject({
      worktree: true,
      startFromOrigin: false,
    });
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  });

  it("shows one project picker with the centered home draft", async () => {
    mock.state.ui.route = { kind: "inbox" };
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true, auto: true };

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.getByRole("heading", { level: 1, name: "What should we work on?" })).toBeTruthy();
    // One project picker: the heading's. The header only names the draft,
    // as T3 Code's does, and the home view has nothing to close.
    expect(screen.getAllByRole("button", { name: /Change project/ })).toHaveLength(1);
    expect(screen.getByRole("heading", { level: 2, name: "New chat" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Close new thread" })).toBeNull();
  });

  it("starts a chat with no folder and no branch controls", async () => {
    mock.createThread.mockResolvedValue(true);
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true };

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.getByRole("heading", { name: "New chat" })).toBeTruthy();
    expect(workspaceTrigger()).toBeNull();
    expect(screen.getByText("Runs in a new folder.")).toBeTruthy();

    fireEvent.change(textarea(), { target: { value: "plan a trip" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
      chat: true,
      workspacePath: "",
      worktree: null,
      startFromOrigin: false,
    });
    // A chat is never remembered as the last folder used.
    expect(
      Object.keys(window.localStorage).filter((key) => key.startsWith("rein.newThread.workspace.")),
    ).toEqual([]);
  });

  it("moves to the other project's own draft when the project changes", async () => {
    writeNewThreadDraft("host_a", "~/code/web", "web work");
    flushDrafts();
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "api work" } });

    // The project is picked in the heading: its picker opens the project list.
    const picker = screen.getByRole("button", { name: /Change project/ });
    await act(async () => {
      fireEvent.pointerDown(picker);
      fireEvent.click(picker);
    });
    expect(await screen.findByRole("listbox", { name: "New thread in…" })).toBeTruthy();
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape" });

    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "~/code/web" };
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(textarea().value).toBe("web work"));
    expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("api work");
  });

  it("leaves the cursor on the heading's picker after 'or start without a project'", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "or start without a project" }));
    expect(mock.openNewThreadOn).toHaveBeenCalledWith({ machine: "local", host: "host_a" }, {});
    expect(mock.state.ui.newThreadPreset).toEqual({ host: "host_a", chat: true, machine: "local" });
    view.rerender(<NewThreadView />);
    await waitFor(() =>
      expect(document.activeElement).toBe(
        screen.getByRole("button", { name: "Change project (No project)" }),
      ),
    );
  });

  it("keeps Start disabled until a project is chosen", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = null;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.change(textarea(), { target: { value: "build it" } });
    const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
    expect(start.disabled).toBe(true);
    expect(start.getAttribute("aria-description")).toBe("Choose a project first.");
  });

  it("puts the cursor in the task box once the chooser has closed", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadChooserOpen = true;

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    textarea().blur();
    expect(document.activeElement).not.toBe(textarea());

    mock.state.ui.newThreadChooserOpen = false;
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(document.activeElement).toBe(textarea()));
  });

  it("is the desktop start screen's home view, with nothing to close", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.route = { kind: "inbox" };

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.queryByRole("button", { name: "Close new thread" })).toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(mock.closeNewThread).not.toHaveBeenCalled();
  });

  it("closes back to a phone's inbox, which is its thread list", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.route = { kind: "inbox" };
    mock.phone = true;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Back to inbox" }));
    expect(mock.closeNewThread).toHaveBeenCalled();
  });

  it("names the screen a phone's back button returns to", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.phone = true;
    mock.state.ui.route = { kind: "inbox" };

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    // Its name holds the word it shows.
    expect(screen.getByRole("button", { name: "Back to inbox" }).textContent).toBe("Inbox");
    view.unmount();

    // Over a thread it goes back to that thread, not the inbox.
    mock.state.ui.route = { kind: "thread" };
    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.getByRole("button", { name: "Back" }).textContent).toBe("Back");
    expect(screen.queryByRole("button", { name: "Close new thread" })).toBeNull();
  });

  it("drops the heading on a short phone and puts the project and computer over the composer", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };
    mock.phone = true;
    // 390×375: under T3's 380 px of room once the nav bar is taken.
    mock.height = 375;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.queryByRole("heading", { level: 1 })).toBeNull();
    const context = screen.getByTestId("draft-context");
    expect(within(context).getByRole("button", { name: "Change project (api)" })).toBeTruthy();
    expect(within(context).getByRole("button", { name: "Host: on atlas" })).toBeTruthy();
    // It sits over the composer.
    const composer = screen.getByRole("group", { name: "New thread message" });
    expect(
      context.compareDocumentPosition(composer) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it("measures the heading's room, goes compact when it is short and comes back with a margin", async () => {
    // The heading is 64 px of text: with its row (64) and padding (48) it
    // needs 176 px of room.
    let room = 300;
    // Every observer the draft makes (the heading's room, the box's width).
    const callbacks: Array<() => void> = [];
    const notify = () => {
      for (const callback of callbacks) callback();
    };
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(callback: () => void) {
          callbacks.push(callback);
        }
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    const heights = vi
      .spyOn(HTMLElement.prototype, "clientHeight", "get")
      .mockImplementation(function (this: HTMLElement) {
        return this.classList.contains("q-draft-ph-room") ? room : 0;
      });
    const offsets = vi
      .spyOn(HTMLElement.prototype, "offsetHeight", "get")
      .mockImplementation(function (this: HTMLElement) {
        if (this.tagName === "H1") return 64;
        return this.getAttribute("data-testid") === "draft-context" ? 44 : 0;
      });
    try {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };
      mock.phone = true;
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      const compact = () => screen.queryByTestId("draft-context") !== null;
      expect(compact()).toBe(false);
      expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();

      // Files and a long prompt take the room: under 176 px, compact.
      room = 150;
      act(() => notify());
      expect(compact()).toBe(true);
      expect(screen.queryByRole("heading", { level: 1 })).toBeNull();

      // Giving the row back would make 190 px: not the 192 it waits for.
      room = 140;
      act(() => notify());
      expect(compact()).toBe(true);

      // 150 + 50 = 200 px: the heading comes back, whole.
      room = 150;
      act(() => notify());
      expect(compact()).toBe(false);
      expect(screen.getByRole("heading", { level: 1 })).toBeTruthy();
    } finally {
      heights.mockRestore();
      offsets.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("counts the row under the heading as it is laid out, two lines when a chat's chips wrap", async () => {
    const callbacks: Array<() => void> = [];
    const notify = () => {
      for (const callback of callbacks) callback();
    };
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(callback: () => void) {
          callbacks.push(callback);
        }
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    let row = 96;
    const heights = vi
      .spyOn(HTMLElement.prototype, "clientHeight", "get")
      .mockImplementation(function (this: HTMLElement) {
        if (!this.classList.contains("q-draft-ph-room")) return 0;
        // Compact, the project and machine row (and its gap) take 50 px of it.
        return document.querySelector("[data-testid=draft-context]") ? 150 : 200;
      });
    const offsets = vi
      .spyOn(HTMLElement.prototype, "offsetHeight", "get")
      .mockImplementation(function (this: HTMLElement) {
        if (this.tagName === "H1") return 64;
        if (this.classList.contains("q-ph-hero-row")) return row;
        return this.getAttribute("data-testid") === "draft-context" ? 44 : 0;
      });
    try {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.state.ui.newThreadPreset = { host: "host_a", chat: true };
      mock.phone = true;
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      // Two rows of chips (96 px): 64 + 96 + 48 = 208 px, more than the 200
      // px of room. One assumed row (64 px) would have called it a fit.
      expect(screen.queryByTestId("draft-context")).not.toBeNull();
      // While compact the row is not shown; the last measure still counts.
      row = 0;
      act(() => notify());
      expect(screen.queryByTestId("draft-context")).not.toBeNull();
    } finally {
      heights.mockRestore();
      offsets.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it.each([
    [568, "a 320×568 phone"],
    [508, "a 390×508 phone with its keyboard up"],
    [441, "just over the compact height"],
  ])("keeps the heading at %i px tall (%s)", async (height) => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };
    mock.phone = true;
    mock.height = height;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(screen.getByRole("heading", { level: 1 }).textContent).toContain("api");
    expect(screen.queryByTestId("draft-context")).toBeNull();
  });

  it("names the computer as T3's phone does: 'on ‹machine›' with a right chevron", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.phone = true;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    // Its name holds what it shows.
    const chip = screen.getByRole("button", { name: "Host: on atlas" });
    expect(chip.textContent).toBe("on atlas");
    expect(chip.querySelector(".lucide-monitor")).toBeTruthy();
    expect(chip.querySelector(".lucide-chevron-right")).toBeTruthy();
  });

  it("keeps the stash, the model, the mic and Start in one trailing group", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    const start = screen.getByRole("button", { name: "Start" });
    const group = start.closest(".q-comp-r");
    expect(group).toBeTruthy();
    expect(group?.contains(modelTrigger())).toBe(true);
    // The leading tools are outside it, so the group can wrap on its own.
    expect(group?.contains(screen.getByRole("button", { name: "Attach files" }))).toBe(false);
  });

  it("marks the phone's controls row as scrolling while it is wider than its room", async () => {
    let scroll = 400;
    let left = 0;
    const scrollWidth = vi
      .spyOn(HTMLElement.prototype, "scrollWidth", "get")
      .mockImplementation(function (this: HTMLElement) {
        return this.classList.contains("q-tctrls") ? scroll : 0;
      });
    const clientWidth = vi
      .spyOn(HTMLElement.prototype, "clientWidth", "get")
      .mockImplementation(function (this: HTMLElement) {
        return this.classList.contains("q-tctrls") ? 200 : 0;
      });
    const scrollLeft = vi
      .spyOn(HTMLElement.prototype, "scrollLeft", "get")
      .mockImplementation(() => left);
    try {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.phone = true;
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
      const row = document.querySelector(".q-draft-comp .q-tctrls") as HTMLElement;
      expect(row.hasAttribute("data-overflow")).toBe(true);
      expect(row.hasAttribute("data-at-end")).toBe(false);
      // Scrolled to its end: nothing more is hidden there.
      left = 200;
      fireEvent.scroll(row);
      expect(row.hasAttribute("data-at-end")).toBe(true);
      // Wide enough: no fade at all.
      scroll = 200;
      left = 0;
      fireEvent.scroll(row);
      expect(row.hasAttribute("data-overflow")).toBe(false);
    } finally {
      scrollWidth.mockRestore();
      clientWidth.mockRestore();
      scrollLeft.mockRestore();
    }
  });

  it("asks just 'Ask anything' on a phone, with T3's plus to attach", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };
    mock.phone = true;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(textarea().placeholder).toBe("Ask anything");
    const attach = screen.getByRole("button", { name: "Attach files" });
    expect(attach.querySelector(".lucide-plus")).toBeTruthy();
    expect(attach.querySelector(".lucide-paperclip")).toBeNull();
  });

  it("switches Local and New worktree with one tap on a phone, as T3's phone app does", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    mock.phone = true;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    const toggle = () => screen.getByRole("button", { name: /^(Local|New worktree)$/ });
    // Named by the word it shows, which is its state: no pressed state that
    // would read Local as "off".
    expect(toggle().textContent).toBe("Local");
    expect(toggle().hasAttribute("aria-pressed")).toBe(false);
    expect(toggle().getAttribute("aria-label")).toBeNull();
    expect(toggle().getAttribute("aria-haspopup")).toBeNull();
    expect(toggle().querySelector(".lucide-chevron-down")).toBeNull();
    expect(toggle().querySelector(".lucide-folder")).toBeTruthy();
    // Its description says what it is and what a tap does.
    const hint = () =>
      (toggle().getAttribute("aria-describedby") ?? "")
        .split(" ")
        .map((id) => document.getElementById(id)?.textContent)
        .join(" · ");
    expect(hint()).toBe("Where the agent works · Switches to a new worktree");

    fireEvent.click(toggle());
    expect(screen.getByRole("button", { name: "New worktree" })).toBe(toggle());
    expect(toggle().hasAttribute("aria-pressed")).toBe(false);
    expect(toggle().querySelector(".lucide-folder-git-2")).toBeTruthy();
    expect(hint()).toBe("Where the agent works · Switches to the project's own checkout");
    expect(screen.queryByRole("menuitemradio")).toBeNull();
    // A worktree offers From origin.
    expect(
      screen.getByRole("switch", { name: "Start the worktree from the remote's default branch" }),
    ).toBeTruthy();

    fireEvent.click(toggle());
    expect(screen.getByRole("button", { name: "Local" }).hasAttribute("aria-pressed")).toBe(false);
  });

  it("locks where the agent works while a start runs, as T3 locks its draft", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
    mock.phone = true;

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    const toggle = screen.getByRole("button", { name: "Local" }) as HTMLButtonElement;
    expect(toggle.disabled).toBe(false);
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect(toggle.disabled).toBe(true));
    // The start answers, so nothing is left running for the next draft.
    await act(async () => answer(true));
  });

  it("locks the desktop's Local / New worktree menu while a start runs", async () => {
    let answer: (ok: boolean) => void = () => undefined;
    mock.createThread.mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          answer = resolve;
        }),
    );
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect((workspaceTrigger() as HTMLButtonElement).disabled).toBe(false);
    fireEvent.change(textarea(), { target: { value: "build it" } });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await waitFor(() => expect((workspaceTrigger() as HTMLButtonElement).disabled).toBe(true));
    await act(async () => answer(true));
  });

  it("keeps T3's Local / New worktree menu on a desktop", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(workspaceTrigger()?.getAttribute("aria-haspopup")).toBe("menu");
    await chooseWorktree();
    expect(workspaceTrigger()?.getAttribute("aria-label")).toBe(
      "Where the agent works: New worktree",
    );
  });

  it("names the computer plainly in the desktop row under the composer", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    const chip = screen.getByRole("button", { name: "Host: atlas" });
    expect(chip.textContent).toBe("atlas");
    expect(chip.querySelector(".lucide-monitor")).toBeTruthy();
  });

  it("puts the cursor in the task box on a phone even when the chooser handed it to the back button", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadChooserOpen = true;
    mock.phone = true;

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    // The full-screen chooser closes and returns focus to the nav bar.
    act(() => screen.getByRole("button", { name: "Back" }).focus());

    mock.state.ui.newThreadChooserOpen = false;
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(document.activeElement).toBe(textarea()));
  });

  it("leaves the cursor in a field the person is typing in elsewhere", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.route = { kind: "inbox" };
    const search = document.createElement("input");
    document.body.append(search);
    search.focus();

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    await act(() => new Promise((resolve) => setTimeout(resolve, 400)));
    expect(document.activeElement).toBe(search);
    search.remove();
  });

  it("starts on a configured agent when no built-in harness is installed", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.rows = [
      { harness: "claude_code", installed: null },
      { harness: "codex", installed: null },
    ];
    mock.harness.agents = [
      {
        id: "demo",
        name: "Demo agent",
        command: "demo-agent",
        env: {},
        working_dir: { kind: "thread_workspace" },
        installed: true,
        models: [{ id: "cached-model", name: "Cached" }],
        modes: [],
        version: null,
        path: "/usr/bin/demo-agent",
      },
    ];

    render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Demo agent"));
    expect((modelTrigger() as HTMLButtonElement).disabled).toBe(false);
  });

  it("moves to another agent when the one in use cannot start the chat it became", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.harness.rows = [{ harness: "claude_code", installed: null }];
    const agent = (id: string, name: string, fixed: boolean) => ({
      id,
      name,
      command: id,
      env: {},
      working_dir: fixed
        ? { kind: "fixed_path", path: "/srv/fixed" }
        : { kind: "thread_workspace" },
      installed: true,
      models: [{ id: `${id}-model`, name: null }],
      modes: [],
      version: null,
      path: `/usr/bin/${id}`,
    });
    mock.harness.agents = [agent("fixed", "Fixed agent", true), agent("free", "Free agent", false)];

    const view = render(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Fixed agent"));
    // "or start without a project": the fixed-folder agent cannot run a chat.
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true };
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(providerShown()).toBe("Free agent"));
  });

  it("closes a draft the start screen picked when the host changes under it, keeping its files", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.route = { kind: "inbox" };
    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api", auto: true };

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(mock.closeNewThread).not.toHaveBeenCalled();
    // Another daemon: its host replaces this one.
    mock.state.hosts = { host_b: host("host_b", "orion") };
    mock.state.localHostId = "host_b";
    view.rerender(<NewThreadView />);
    await waitFor(() => expect(mock.closeNewThread).toHaveBeenCalled());
    // The old host's draft keeps its attachments, like its text: they come
    // back when the draft is opened on that host.
    expect(mock.discarded).toEqual([]);
  });

  it("keeps its uploads when the shell unmounts it (Back, navigating)", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    view.unmount();
    expect(mock.discarded).toEqual([]);
  });

  it("keeps the start screen's draft when the person picks another host", async () => {
    mock.state.hosts = { host_a: host("host_a", "alpha"), host_b: host("host_b", "beta") };
    mock.state.localHostId = null;
    mock.state.ui.route = { kind: "inbox" };
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true, auto: true };

    render(<NewThreadView />);
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: alpha" })).toBeTruthy());
    fireEvent.pointerDown(screen.getByRole("button", { name: "Host: alpha" }), {
      button: 0,
      ctrlKey: false,
      pointerType: "mouse",
    });
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /beta/ }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Host: beta" })).toBeTruthy());
    expect(mock.closeNewThread).not.toHaveBeenCalled();
  });

  it("keeps its close button when a failed start moves the route to the start screen", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    // A refused start navigates to the start screen and keeps the draft.
    mock.state.ui.route = { kind: "inbox" };
    view.rerender(<NewThreadView />);
    expect(screen.getByRole("button", { name: "Close new thread" })).toBeTruthy();
  });

  it("remembers the project the person chose, not the start screen's own pick", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";
    mock.state.ui.newThreadPreset = { host: "host_a", chat: true, auto: true };

    const view = render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    expect(readHomeTarget()).toBeNull();

    mock.state.ui.newThreadPreset = { host: "host_a", workspace: "/tmp/api" };
    view.rerender(<NewThreadView />);
    await waitFor(() =>
      expect(readHomeTarget()).toEqual({ workspace: "/tmp/api", host: "host_a" }),
    );
  });

  it("closes on Escape", async () => {
    mock.state.hosts = { host_a: host("host_a", "atlas") };
    mock.state.localHostId = "host_a";

    render(<NewThreadView />);
    await waitFor(() => expect(textarea().disabled).toBe(false));
    fireEvent.keyDown(window, { key: "Escape" });
    expect(mock.closeNewThread).toHaveBeenCalled();
  });

  describe("the same composer as a thread (ADR-119)", () => {
    const ready = async () => {
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
    };

    it("starts on Enter when Enter sends, and keeps Shift+Enter a newline", async () => {
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      fireEvent.keyDown(textarea(), { key: "Enter", shiftKey: true });
      expect(mock.createThread).not.toHaveBeenCalled();
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ prompt: "build it" });
    });

    it("makes an on-screen keyboard's Enter a newline, not a start", async () => {
      vi.stubGlobal("matchMedia", (query: string) => ({
        matches: query === "(pointer: coarse)",
        media: query,
        onchange: null,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        addListener: () => undefined,
        removeListener: () => undefined,
        dispatchEvent: () => false,
      }));
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      const enter = createEvent.keyDown(textarea(), { key: "Enter", code: "" });
      fireEvent(textarea(), enter);
      await act(async () => undefined);
      try {
        expect(enter.defaultPrevented).toBe(false);
        expect(mock.createThread).not.toHaveBeenCalled();
      } finally {
        vi.unstubAllGlobals();
      }
    });

    it("starts only on Cmd/Ctrl+Enter when Enter makes a new line", async () => {
      setMultilineEnter(true);
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await act(async () => undefined);
      expect(mock.createThread).not.toHaveBeenCalled();
      fireEvent.keyDown(textarea(), { key: "Enter", ctrlKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
    });

    it("recalls the folder's earlier prompts with ArrowUp", async () => {
      mock.state.threads = {
        t1: {
          thread_id: "t1",
          host: "host_a",
          workspace_path: DEFAULT_NEW_THREAD_WORKSPACE,
          last_activity: "2026-12-01T00:00:00Z",
        },
      };
      mock.state.logs = {
        t1: {
          turns: [{ items: [{ kind: "message", role: "user", text: "run the tests" }] }],
          pending: [],
        },
      };
      await ready();
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");
    });

    const earlierPrompt = () => {
      mock.state.threads = {
        t1: {
          thread_id: "t1",
          host: "host_a",
          workspace_path: DEFAULT_NEW_THREAD_WORKSPACE,
          last_activity: "2026-12-01T00:00:00Z",
        },
      };
      mock.state.logs = {
        t1: {
          turns: [{ items: [{ kind: "message", role: "user", text: "run the tests" }] }],
          pending: [],
        },
      };
    };

    it("starts the recalled prompt from an empty draft", async () => {
      earlierPrompt();
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ prompt: "run the tests" });
    });

    it("starts the recalled prompt and keeps the saved draft", async () => {
      earlierPrompt();
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.change(textarea(), { target: { value: "half-written idea" } });
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({ prompt: "run the tests" });
      await waitFor(() => expect(textarea().value).toBe("half-written idea"));
      flushDrafts();
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("half-written idea");
    });

    it("starts in the background with Cmd/Ctrl+Alt+Enter and clears the draft for the next task", async () => {
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        prompt: "first task",
        background: true,
        fromDraft: true,
      });
      // The draft is free at once: empty, Start not busy, still open.
      expect(textarea().value).toBe("");
      expect(screen.queryByRole("button", { name: "Starting…" })).toBeNull();
      expect(mock.closeNewThread).not.toHaveBeenCalled();
      // A background start is not saved with the slot, which stays free.
      expect(readPendingDraftStart("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBeNull();

      fireEvent.change(textarea(), { target: { value: "second task" } });
      await act(async () => finish(true));
      expect(textarea().value).toBe("second task");
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ variant: "info", title: expect.stringContaining("first task") }),
      );
    });

    it("puts a refused background start back into an empty draft", async () => {
      mock.createThread.mockResolvedValue(false);
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await waitFor(() => expect(textarea().value).toBe("first task"));
      expect(mock.pushToast).not.toHaveBeenCalled();
    });

    it("offers the local branch when a background start cannot reach the remote", async () => {
      mock.createThread.mockResolvedValueOnce(false);
      mock.startError = {
        code: "origin_unavailable",
        message: "could not reach the remote `origin`: offline",
        hint: null,
      };
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(textarea().value).toBe("first task"));
      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toContain("could not reach the remote `origin`: offline");

      mock.createThread.mockResolvedValueOnce(true);
      fireEvent.click(screen.getByRole("button", { name: "Start from local branch" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
      expect(mock.createThread.mock.calls[1]?.[0]).toMatchObject({
        prompt: "first task",
        startFromOrigin: false,
      });
    });

    it("closes a recall opened while a refused background start comes back into the empty draft", async () => {
      earlierPrompt();
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");

      await act(async () => finish(false));
      expect(textarea().value).toBe("first task");
      // A retry starts the restored draft and clears it, so a second press
      // cannot start the same thread again.
      mock.createThread.mockResolvedValue(true);
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
      expect(mock.createThread.mock.calls[1]?.[0]).toMatchObject({ prompt: "first task" });
      await waitFor(() => expect(textarea().value).toBe(""));
    });

    it("starts dictated words added during a recall and clears the draft", async () => {
      earlierPrompt();
      mock.createThread.mockResolvedValue(true);
      await ready();
      fireEvent.change(textarea(), { target: { value: "half-written idea" } });
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");
      // The words land in the recalled prompt: the box is the draft again.
      fireEvent.click(screen.getByRole("button", { name: "Test dictation" }));
      expect(textarea().value).toBe("run the tests spoken words");
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      expect(mock.createThread.mock.calls[0]?.[0]).toMatchObject({
        prompt: "run the tests spoken words",
      });
      // Nothing is offered again: the box and the slot's draft are empty.
      await waitFor(() => expect(textarea().value).toBe(""));
      flushDrafts();
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("");
    });

    it("stashes a refused background start when the draft already has new text", async () => {
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      fireEvent.change(textarea(), { target: { value: "second task" } });
      await act(async () => finish(false));
      // The newer text stays; the refused prompt waits in the stash.
      expect(textarea().value).toBe("second task");
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: expect.stringContaining("first task") }),
      );
      expect(
        readStashes(stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE)).map(
          (stash) => stash.text,
        ),
      ).toEqual(["first task"]);
      fireEvent.change(textarea(), { target: { value: "" } });
      fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      expect(textarea().value).toBe("first task");
    });

    it("starts nothing on AltGr+Enter, which Windows reports as Ctrl+Alt+Enter", async () => {
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      const press = createEvent.keyDown(textarea(), {
        key: "Enter",
        code: "Enter",
        ctrlKey: true,
        altKey: true,
      });
      Object.defineProperty(press, "getModifierState", {
        value: (key: string) => key === "AltGraph",
      });
      fireEvent(textarea(), press);
      await act(async () => undefined);
      expect(mock.createThread).not.toHaveBeenCalled();
      expect(textarea().value).toBe("first task");
    });

    it("puts a refused background start's chips back, and mixes none with a chip added since", async () => {
      resetReferenceMemory();
      const key = referencesKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      const chip = { kind: "thread" as const, threadId: "thr_a", host: "host_a", title: "Alpha" };
      writeReferences(key, [chip]);
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await waitFor(() => expect(readReferences(key)).toEqual([]));
      await act(async () => finish(false));
      expect(textarea().value).toBe("first task");
      expect(readReferences(key)).toEqual([chip]);

      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
      // The next task has a chip already while this one runs.
      const next = { ...chip, threadId: "thr_b", title: "Beta" };
      act(() => writeReferences(key, [next]));
      await act(async () => finish(false));
      expect(textarea().value).toBe("");
      expect(readReferences(key)).toEqual([next]);
      expect(
        readStashes(stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE)),
      ).toMatchObject([{ text: "first task", references: [chip] }]);
    });

    it("starts with the chips there when the file check ends, not the ones the press rendered", async () => {
      resetReferenceMemory();
      mock.createThread.mockResolvedValue(true);
      const key = referencesKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      const chip = (threadId: string, title: string) => ({
        kind: "thread" as const,
        threadId,
        host: "host_a",
        title,
      });
      writeReferences(key, [chip("thr_gone", "Removed meanwhile")]);
      let answer: () => void = () => undefined;
      const prepareSubmit = vi.fn(async () => {
        await new Promise<void>((resolve) => {
          answer = resolve;
        });
        return mock.submissionOf([]);
      });
      mock.attachments.prepareSubmit = prepareSubmit;
      await ready();
      fireEvent.change(textarea(), { target: { value: "look at these" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(prepareSubmit).toHaveBeenCalledTimes(1));

      // During the check one chip is removed and another is added.
      act(() => writeReferences(key, [chip("thr_new", "Added meanwhile")]));
      await act(async () => answer());

      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      const prompt = String(mock.createThread.mock.calls[0]?.[0]?.prompt ?? "");
      expect(prompt).toContain("Added meanwhile");
      expect(prompt).not.toContain("Removed meanwhile");
      await waitFor(() => expect(readReferences(key)).toEqual([]));
    });

    it("leaves a chip added with the next task's words out of the start on its way", async () => {
      resetReferenceMemory();
      mock.createThread.mockResolvedValue(true);
      const key = referencesKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      const chip = (threadId: string, title: string) => ({
        kind: "thread" as const,
        threadId,
        host: "host_a",
        title,
      });
      writeReferences(key, [chip("thr_first", "Of the first")]);
      let answer: () => void = () => undefined;
      const prepareSubmit = vi.fn(async () => {
        await new Promise<void>((resolve) => {
          answer = resolve;
        });
        return mock.submissionOf([]);
      });
      mock.attachments.prepareSubmit = prepareSubmit;
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter" });
      await waitFor(() => expect(prepareSubmit).toHaveBeenCalledTimes(1));

      // Not even the same words, typed again, are the start on its way.
      fireEvent.change(textarea(), { target: { value: "first task, and" } });
      fireEvent.change(textarea(), { target: { value: "first task" } });
      act(() =>
        writeReferences(key, [...readReferences(key), chip("thr_second", "Of the second")]),
      );
      await act(async () => answer());

      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      const prompt = String(mock.createThread.mock.calls[0]?.[0]?.prompt ?? "");
      expect(prompt).toContain("Of the first");
      expect(prompt).not.toContain("Of the second");
    });

    it("stashes a refused recalled background start beside the draft, in a full list too", async () => {
      earlierPrompt();
      const key = stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      for (let index = 0; index < MAX_STASHES; index += 1) {
        pushStash(key, { text: `kept ${index}`, attachments: [], references: [], at: index });
      }
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "half-written idea" } });
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await waitFor(() => expect(textarea().value).toBe("half-written idea"));
      await act(async () => finish(false));
      expect(textarea().value).toBe("half-written idea");
      flushDrafts();
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("half-written idea");
      expect(readStashes(key).at(-1)).toMatchObject({ text: "run the tests" });
      expect(mock.pushToast).toHaveBeenLastCalledWith(
        expect.objectContaining({ title: expect.stringContaining("in this draft's stash") }),
      );
    });

    it("keeps a recall opened while a refused background start lands in a full stash", async () => {
      earlierPrompt();
      const key = stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      for (let index = 0; index < MAX_STASHES; index += 1) {
        pushStash(key, { text: `kept ${index}`, attachments: [], references: [], at: index });
      }
      let finish: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            finish = resolve;
          }),
      );
      await ready();
      fireEvent.change(textarea(), { target: { value: "first task" } });
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      fireEvent.change(textarea(), { target: { value: "next idea" } });
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");

      await act(async () => finish(false));
      expect(textarea().value).toBe("run the tests");
      flushDrafts();
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("next idea");
      expect(readStashes(key).at(-1)).toMatchObject({ text: "first task" });
    });

    it("attaches files dropped on the draft", async () => {
      const before = mock.attachments.addFiles;
      const added = vi.fn();
      mock.attachments.addFiles = added;
      try {
        await ready();
        const box = screen.getByRole("group", { name: "New thread message" });
        const file = new File(["hello"], "notes.txt", { type: "text/plain" });
        const dataTransfer = { types: ["Files"], files: [file], dropEffect: "none" };
        fireEvent.dragEnter(box, { dataTransfer });
        expect(screen.getByText("Drop files to attach")).toBeTruthy();
        fireEvent.dragOver(box, { dataTransfer });
        fireEvent.drop(box, { dataTransfer });
        expect(added).toHaveBeenCalledWith([file]);
        expect(screen.queryByText("Drop files to attach")).toBeNull();
      } finally {
        mock.attachments.addFiles = before;
      }
    });

    it("stashes the draft with Cmd/Ctrl+S and brings it back", async () => {
      await ready();
      fireEvent.change(textarea(), { target: { value: "later" } });
      fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      expect(textarea().value).toBe("");
      expect(screen.getByRole("button", { name: "Bring back the stashed prompt" })).toBeTruthy();
      fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      expect(textarea().value).toBe("later");
    });

    it("stashes a recalled prompt and keeps the saved draft", async () => {
      earlierPrompt();
      await ready();
      fireEvent.change(textarea(), { target: { value: "half-written idea" } });
      fireEvent.keyDown(textarea(), { key: "ArrowUp" });
      expect(textarea().value).toBe("run the tests");
      fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      expect(textarea().value).toBe("half-written idea");
      flushDrafts();
      expect(readNewThreadDraft("host_a", DEFAULT_NEW_THREAD_WORKSPACE)).toBe("half-written idea");
    });

    it("stashes a recalled prompt alone and leaves the draft's files and chips", async () => {
      earlierPrompt();
      resetReferenceMemory();
      const refsKey = referencesKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE);
      const chip = { kind: "thread" as const, threadId: "thr_a", host: "host_a", title: "Alpha" };
      writeReferences(refsKey, [chip]);
      const file = { id: "blob_draft", name: "draft.png", mime: "image/png", size: 4 };
      const before = mock.attachments.attachments;
      mock.attachments.attachments = [file];
      try {
        await ready();
        fireEvent.change(textarea(), { target: { value: "half-written idea" } });
        fireEvent.keyDown(textarea(), { key: "ArrowUp" });
        expect(textarea().value).toBe("run the tests");
        fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });

        expect(textarea().value).toBe("half-written idea");
        expect(mock.discarded).toEqual([]);
        expect(readReferences(refsKey)).toEqual([chip]);
        const [stashed] = readStashes(
          stashKey("new-thread", "host_a", DEFAULT_NEW_THREAD_WORKSPACE),
        );
        expect(stashed).toMatchObject({ text: "run the tests", attachments: [], references: [] });
      } finally {
        mock.attachments.attachments = before;
      }
    });

    it("keeps a waiting stash when another prompt is stashed", async () => {
      await ready();
      const stash = () => fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      fireEvent.change(textarea(), { target: { value: "first" } });
      stash();
      fireEvent.change(textarea(), { target: { value: "second" } });
      stash();
      expect(textarea().value).toBe("");
      stash();
      expect(textarea().value).toBe("second");
      fireEvent.change(textarea(), { target: { value: "" } });
      stash();
      expect(textarea().value).toBe("first");
    });

    it("toggles Local and New worktree with the workspace mode chord on a git project", async () => {
      mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
      await ready();
      const checked = () => workspaceTrigger()?.getAttribute("aria-label");
      expect(checked()).toBe("Where the agent works: Local");
      // What the shortcut dispatcher sends for Cmd/Ctrl+Shift+X.
      let handled = false;
      act(() => {
        handled = requestComposerPicker("workspaceMode");
      });
      expect(handled).toBe(true);
      expect(checked()).toBe("Where the agent works: New worktree");
    });

    it("does not start in another checkout than the one chosen as Start was pressed", async () => {
      mock.createThread.mockResolvedValue(true);
      mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
      await ready();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      const start = screen.getByRole("button", { name: "Start" }) as HTMLButtonElement;
      fireEvent.pointerDown(start);
      act(() => void requestComposerPicker("workspaceMode"));
      expect(workspaceTrigger()?.getAttribute("aria-label")).toBe(
        "Where the agent works: New worktree",
      );
      mock.pushToast.mockClear();
      fireEvent.click(start, { detail: 1 });
      // Said at once, and no start is on its way.
      expect(mock.pushToast).toHaveBeenCalledTimes(1);
      expect(start.disabled).toBe(false);
    });

    it("leaves the workspace and branch chords alone while a start runs", async () => {
      let answer: (ok: boolean) => void = () => undefined;
      mock.createThread.mockImplementation(
        () =>
          new Promise<boolean>((resolve) => {
            answer = resolve;
          }),
      );
      mock.projects = [{ host: "host_a", path: DEFAULT_NEW_THREAD_WORKSPACE, git: true }];
      await ready();
      fireEvent.change(textarea(), { target: { value: "build it" } });
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect((workspaceTrigger() as HTMLButtonElement).disabled).toBe(true));
      expect(requestComposerPicker("workspaceMode")).toBe(false);
      expect(requestComposerPicker("branch")).toBe(false);
      expect(workspaceTrigger()?.getAttribute("aria-label")).toBe("Where the agent works: Local");
      await act(async () => answer(true));
    });

    it("leaves the chord alone where there is nothing to switch", async () => {
      await ready();
      expect(requestComposerPicker("workspaceMode")).toBe(false);
      expect(requestComposerPicker("branch")).toBe(false);
    });
  });
  /** Beside `features/drafts/slot.test.ts`: the same contents, through the view. */
  describe("a whole draft on every path (ADR-270)", () => {
    const folder = DEFAULT_NEW_THREAD_WORKSPACE;
    const here = newThreadSlot("host_a", folder);
    const key = stashKey("new-thread", "host_a", folder);
    const pr = (number: number, headSha = `head${number}`) => ({
      repo: {
        forge: "github" as const,
        base_url: "https://github.com",
        owner: "acme",
        repo: "widget",
      },
      number,
      headSha,
      title: `Pull ${number}`,
    });
    const file = (id: string) => ({
      id: id.repeat(64),
      name: `${id}.png`,
      mime: "image/png",
      size: 4,
      local_path: "",
    });
    const chip = (id: string) => ({ kind: "thread" as const, threadId: id, host: "h", title: id });
    const nothing: Draft = { text: "", attachments: [], references: [] };
    const contents: Record<string, Draft> = {
      "text only": { ...nothing, text: "words" },
      "a pull request only": { ...nothing, pull: pr(7) },
      "a file only": { ...nothing, attachments: [file("a")], pickedMode: "plan" },
      "a chip only": { ...nothing, references: [chip("thr_a")] },
      everything: {
        text: "words",
        pickedMode: "plan",
        pull: pr(7),
        attachments: [file("a")],
        references: [chip("thr_a")],
      },
    };
    const all = Object.entries(contents);
    /** A pull request alone starts nothing. */
    const startable = all.filter(([what]) => what !== "a pull request only");
    const state = { full: false };
    let quota: { mockRestore: () => void };
    let answers: ((started: boolean) => void)[] = [];
    const draft = () => readSlot(here).draft;
    const stashed = () => readStashes(key).map(({ at: _at, receipt: _receipt, ...rest }) => rest);
    const toasts = () => mock.pushToast.mock.calls.map(([toast]) => toast.title as string);
    const show = async () => {
      cleanup();
      render(<NewThreadView />);
      await waitFor(() => expect(textarea().disabled).toBe(false));
    };
    const background = async () => {
      const before = mock.createThread.mock.calls.length;
      fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(before + 1));
    };
    const answer = (started: boolean) => act(async () => answers.shift()?.(started));
    const bring = async (carry: object, aside?: true) => {
      mock.state.ui.newThreadPreset = {
        host: "host_a",
        workspace: folder,
        carry,
        ...(aside ? { aside } : {}),
      };
      await show();
    };
    const chord = () => act(async () => pressStash());
    const pressStash = () =>
      void fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });

    beforeEach(() => {
      mock.realTrays = true;
      resetStashMemory();
      resetReferenceMemory();
      takeDraft(here, readSlot(here))?.receipt.safe();
      mock.client.prActions = true;
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.projects = [{ host: "host_a", path: folder, git: true }];
      answers = [];
      mock.createThread.mockImplementation(
        () => new Promise((resolve) => void answers.push(resolve)),
      );
      state.full = false;
      const setItem = Storage.prototype.setItem;
      quota = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
        this: Storage,
        name: string,
        value: string,
      ) {
        if (state.full) throw new DOMException("full", "QuotaExceededError");
        setItem.call(this, name, value);
      });
    });
    afterEach(() => {
      quota.mockRestore();
      cleanup();
      takeDraft(here, readSlot(here))?.receipt.safe();
      mock.realTrays = false;
    });

    it("takes over a whole draft that an older build kept, as it opens", async () => {
      const mine = contents.everything as Draft;
      putDraft(here, mine);
      flushDrafts();
      resetKeptHostsForTests();
      setKeptHosts({
        ofThread: () => null,
        ofComputer: () => "machine:m_1",
        ofClient: () => "machine:m_1",
        front: () => "machine:m_1",
        countOf: () => 0,
        hasThread: () => false,
        mayTake: () => true,
        remember: () => undefined,
      });
      const own = newThreadSlot(ownedHost("host_a", "machine:m_1"), folder);
      try {
        // Nobody can say yet whether it is this computer's.
        await show();
        expect(textarea().value).toBe("");
        fireEvent.change(textarea(), { target: { value: "typed meanwhile" } });
        setOldOwner(() => true);
        await show();
        expect(textarea().value).toBe("typed meanwhile");
        expect(draft()).toEqual(mine);
        fireEvent.change(textarea(), { target: { value: "" } });
        await show();
        expect(textarea().value).toBe("words");
        expect(readSlot(own).draft).toEqual(mine);
        const page = document.body.innerHTML;
        for (const part of ["a.png", "thr_a"]) expect(page).toContain(part);
        takeDraft(own, readSlot(own))?.receipt.safe();
      } finally {
        cleanup();
        resetKeptHostsForTests();
      }
    });

    it.each(startable)("%s: is there again after each refused start", async (_what, mine) => {
      putDraft(here, mine);
      await show();
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await answer(false);
      expect(draft()).toEqual(mine);
      for (let start = 0; start < 2; start += 1) {
        await background();
        await answer(false);
        expect(draft()).toEqual(mine);
        expect(textarea().value).toBe(mine.text);
      }
      expect(isDraftStored(here, mine)).toBe(true);
      await background();
      await answer(true);
      // The next task starts where this one did.
      expect(draft()).toEqual({ ...nothing, ...(mine.pull ? { pull: mine.pull } : {}) });
      const [first, , , last] = mock.createThread.mock.calls.map(([input]) => input);
      for (const part of ["prompt", "pull", "attachments", "runtimeMode"]) {
        expect(last?.[part], part).toEqual(first?.[part]);
      }
    });

    it.each(startable)("%s: a refused start and a newer draft stay two", async (_what, mine) => {
      for (const full of [false, true]) {
        mock.pushToast.mockClear();
        putDraft(here, mine);
        await show();
        await background();
        // A local task now: the pull request it started on is taken out.
        takeDraft(here, readSlot(here))?.receipt.safe();
        await show();
        fireEvent.change(textarea(), { target: { value: "a newer task" } });
        flushDrafts();
        state.full = full;
        await answer(false);
        const newer = { ...nothing, text: "a newer task" };
        expect(draft()).toEqual(newer);
        expect(stashed()).toEqual([mine]);
        expect(toasts().at(-1)).toContain("in this draft's stash");
        await answer(true);
        await background();
        expect(mock.createThread.mock.lastCall?.[0]).not.toHaveProperty("pull");
        await answer(true);
        await chord();
        expect(draft()).toEqual(mine);
        state.full = false;
        takeDraft(here, readSlot(here))?.receipt.safe();
      }
    });

    it("does not give a refused start's words to the same pull request's newer commit", async () => {
      putDraft(here, contents.everything as Draft);
      await show();
      await background();
      await bring({ text: "", pull: pr(7, "newer") }, true);
      const newer = { ...nothing, pull: pr(7, "newer") };
      expect(draft()).toEqual(newer);
      state.full = true;
      await answer(false);
      expect(draft()).toEqual(newer);
      expect(stashed()).toEqual([contents.everything]);
    });

    it.each(all)(
      "%s: Work on this PR puts it in the stash, or changes nothing",
      async (_, mine) => {
        const next = { text: "Look at 8.", pull: pr(8) };
        putDraft(here, mine);
        if (mine.pull && !mine.text) {
          // Nobody's work: what a start in the background leaves (see below).
          await bring(next, true);
          expect(draft()).toEqual({ ...nothing, ...next });
          expect(stashed()).toEqual([]);
          return;
        }
        expect(isDraftStored(here, mine)).toBe(true);
        state.full = true;
        await bring(next, true);
        expect(draft()).toEqual(mine);
        expect(toasts()).toEqual([expect.stringContaining("couldn't be stashed")]);
        state.full = false;
        await bring(next, true);
        expect(draft()).toEqual({ ...nothing, ...next });
        expect(stashed()).toEqual([mine]);
      },
    );

    it.each(all)("%s: a draft that moves here leaves it alone", async (_what, mine) => {
      putDraft(here, mine);
      await bring({ text: "Look at 8.", pull: pr(8), filesLeft: 1 });
      expect(draft()).toEqual(mine);
      expect(stashed()).toEqual([]);
      expect(toasts()).toEqual([expect.stringContaining("yours stayed on the other")]);
      if (mine.pull && !mine.text) return;
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      const sent = mock.createThread.mock.calls[0]?.[0];
      expect(sent?.pull).toEqual(mine.pull);
      expect(sent?.attachments).toEqual(mine.attachments);
      expect(sent?.prompt).not.toContain("Look at 8.");
      await answer(false);
    });

    it.each(all)("%s: moves here but for its files, and says so", async (_what, mine) => {
      const { attachments, ...rest } = mine;
      await bring({ ...rest, filesLeft: attachments.length });
      expect(draft()).toEqual({ ...rest, attachments: [] });
      const told = attachments.length > 0 ? [expect.stringContaining("Files don't move")] : [];
      expect(toasts()).toEqual(told);
    });

    it.each(all)("%s: is stashed and comes back, also into a full storage", async (_what, mine) => {
      putDraft(here, mine);
      await show();
      await chord();
      expect(draft()).toEqual(nothing);
      expect(stashed()).toEqual([mine]);
      state.full = true;
      await chord();
      expect(draft()).toEqual(mine);
      // A restart has it from the stash, the only place that is stored.
      expect(parseStashes(window.localStorage.getItem(key))).toMatchObject([mine]);
    });

    it("leaves nothing for the stash after starts in the background on several", async () => {
      for (const number of [7, 8, 9]) {
        await bring({ text: "Look at this pull request.", pull: pr(number) }, true);
        await background();
        await answer(true);
        expect(draft()).toEqual({ ...nothing, pull: pr(number) });
      }
      expect(stashed()).toEqual([]);
      expect(toasts().filter((title) => title.includes("stash"))).toEqual([]);
    });

    it("says which file keeps a prompt from the stash", async () => {
      putDraft(here, contents["text only"] as Draft);
      await show();
      mock.request.mockImplementation(() => new Promise(() => undefined));
      act(() => {
        addAttachmentFiles(newThreadTrayKey("host_a", folder), [new File(["a"], "a.txt")], {
          ...mock.client,
          getSnapshot: () => ({ status: "online" }),
        } as never);
      });
      await chord();
      expect(toasts().at(-1)).toContain("isn't uploaded");
      expect(draft().text).toBe("words");
      const { keys } = readSlot(here);
      discardAttachmentDrafts(newThreadTrayKey("host_a", folder), keys);
    });

    describe("changed by something else than the view on screen", () => {
      const OTHER: Draft = {
        text: "other words",
        pull: pr(8),
        attachments: [file("c")],
        references: [chip("thr_c")],
      };
      const mine = contents.everything as Draft;
      /** Another tab: its own stores over the same storage. */
      let tab: typeof import("@/features/drafts/slot");
      beforeAll(async () => {
        // With trays of its own: a mock is one for all that import it.
        vi.doUnmock("@/features/attachments/use-attachments");
        vi.resetModules();
        tab = await import("@/features/drafts/slot");
      });
      const replace = () => {
        tab.takeDraft(here, tab.readSlot(here))?.receipt.safe();
        tab.putDraft(here, OTHER);
      };
      const shown = () => ({
        text: textarea().value,
        pull: screen.queryByText(/Pull \d/)?.textContent ?? null,
        files: screen.queryAllByText(/^[abc]\.png$/).map((chip) => chip.textContent),
        chips: [...document.querySelectorAll("[data-reference] [role=note]")].map(
          (chip) => chip.textContent,
        ),
      });
      /** The other tab's draft is as it was; opened again, the box shows it whole. */
      const otherIsWhole = async () => {
        flushDrafts();
        expect(tab.readSlot(here).draft).toEqual(OTHER);
        mock.state.ui.newThreadPreset = { host: "host_a", workspace: folder };
        await show();
        expect(shown()).toMatchObject({ text: "other words", chips: ["thr_c"] });
        expect(shown().pull).toContain("Pull 8");
        expect(draft()).toEqual(OTHER);
      };
      const inAnotherWindow = expect.stringContaining("changed in another window");

      it("shows a refused start in the view opened since, which can then not write over it", async () => {
        putDraft(here, mine);
        await show();
        const waits = vi.fn();
        state.full = true;
        await act(async () => void addWords(here, "a note").then(waits));
        await background();
        // Back, and the same project again: empty, but for the pull request.
        await show();
        expect(textarea().value).toBe("");
        await answer(false);
        expect(textarea().value).toBe("words\n\na note");
        expect(draft()).toEqual({ ...mine, text: "words\n\na note" });
        // Said here too: the view that started it is gone.
        expect(toasts().at(-1)).toContain("back in its project's draft");
        state.full = false;
        fireEvent.change(textarea(), { target: { value: `${textarea().value}, seen` } });
        flushDrafts();
        await act(async () => undefined);
        expect(waits).toHaveBeenCalledOnce();
        expect(stashed()).toEqual([]);
      });

      it("shows a draft whole, as it was when the box opened", async () => {
        putDraft(here, mine);
        await show();
        const before = shown();
        const keys = Object.keys(window.localStorage);
        replace();
        act(() => {
          for (const name of new Set([...keys, ...Object.keys(window.localStorage)])) {
            const newValue = window.localStorage.getItem(name);
            window.dispatchEvent(new StorageEvent("storage", { key: name, newValue }));
          }
        });
        expect(shown()).toEqual(before);
        await otherIsWhole();
      });

      it("starts no pull request that another tab changed, and says why", async () => {
        putDraft(here, mine);
        await show();
        fireEvent.click(screen.getByRole("button", { name: "Start" }));
        // While the files are checked, or any time before.
        replace();
        await act(async () => new Promise((resolve) => setTimeout(resolve)));
        expect(mock.createThread).not.toHaveBeenCalled();
        expect(toasts()).toEqual([inAnotherWindow]);
        await otherIsWhole();
      });

      it("starts the words on screen without a pull request, and leaves the other tab's", async () => {
        putDraft(here, contents["text only"] as Draft);
        await show();
        replace();
        fireEvent.click(screen.getByRole("button", { name: "Start" }));
        await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
        const sent = mock.createThread.mock.calls[0]?.[0];
        expect(sent).toMatchObject({ prompt: "words", attachments: [], worktree: null });
        expect(sent).not.toHaveProperty("pull");
        await answer(true);
        expect(tab.readSlot(here).draft).toEqual(OTHER);
      });

      it.each(startable)(
        "%s: the stash chord puts aside what is on screen",
        async (_, onScreen) => {
          putDraft(here, onScreen);
          await show();
          replace();
          await chord();
          expect(stashed()).toEqual([onScreen]);
          expect(shown()).toMatchObject({ text: "", pull: null, chips: [] });
          await show();
          expect(draft()).toEqual(nothing);
        },
      );

      it.each([
        ["an empty box", nothing, []],
        ["an empty box", nothing, [mine]],
        ["a box with a pull request only", contents["a pull request only"] as Draft, []],
        ["a box with a pull request only", contents["a pull request only"] as Draft, [mine]],
      ])(
        "the stash chord in %s shows the other tab's draft (stashed: %#)",
        async (_what, onScreen, waiting) => {
          for (const draft of waiting) pushStash(key, { ...draft, at: 1 });
          putDraft(here, onScreen);
          await show();
          replace();
          const before = { ...window.localStorage };
          for (const part of ["other words", "thr_c", "c.png"]) {
            expect(Object.values(before).join()).toContain(part);
          }
          await chord();
          flushDrafts();
          expect(shown()).toMatchObject({ text: "other words", chips: ["thr_c"] });
          expect(shown().pull).toContain("Pull 8");
          expect(screen.getAllByText("c.png").length).toBeGreaterThan(0);
          expect({ ...window.localStorage }).toEqual(before);
          expect(stashed()).toEqual(waiting);
          // It is this window's from then on.
          await chord();
          expect(stashed()).toEqual([...waiting, OTHER]);
        },
      );

      it.each(["a file only", "a chip only"])(
        "the stash chord in an empty box shows %s of the other tab",
        async (what) => {
          await show();
          tab.putDraft(here, contents[what] as Draft);
          await chord();
          expect(screen.getAllByText(what === "a file only" ? "a.png" : "thr_a")).not.toEqual([]);
        },
      );

      it.each(["a full stash", "a full storage", "an unfinished upload"])(
        "the stash chord leaves the other tab's draft alone with %s",
        async (why) => {
          putDraft(here, { ...nothing, text: "words", references: [chip("thr_a")] });
          await show();
          const trayKey = newThreadTrayKey("host_a", folder);
          if (why === "a full stash") {
            for (let at = 0; at < MAX_STASHES; at += 1) {
              pushStash(key, { ...nothing, text: `kept ${at}`, at });
            }
          }
          if (why === "an unfinished upload") {
            mock.request.mockImplementation(() => new Promise(() => undefined));
            const large = new File([new Uint8Array(800 * 1024)], "large.bin");
            act(() => {
              addAttachmentFiles(trayKey, [large], {
                ...mock.client,
                getSnapshot: () => ({ status: "online" }),
              } as never);
            });
          }
          replace();
          const before = { ...window.localStorage };
          for (const part of ["other words", "thr_c", "c.png"]) {
            expect(Object.values(before).join()).toContain(part);
          }
          state.full = why === "a full storage";
          await chord();
          flushDrafts();
          state.full = false;
          expect({ ...window.localStorage }).toEqual(before);
          expect(textarea().value).toBe("words");
          expect(toasts().at(-1)).toMatch(/stash/);
          discardAttachmentDrafts(trayKey, readSlot(here).keys);
        },
      );

      it.each([true, false])(
        "a finished start takes out only the references it sent (event delivered: %s)",
        async (delivered) => {
          putDraft(here, { ...nothing, text: "words", references: [chip("thr_a")] });
          await show();
          fireEvent.click(await screen.findByRole("button", { name: "Start" }));
          await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
          const refs = referencesKey("new-thread", "host_a", folder);
          const newValue = JSON.stringify([chip("thr_a"), chip("thr_b")]);
          window.localStorage.setItem(refs, newValue);
          if (delivered) {
            act(
              () => void window.dispatchEvent(new StorageEvent("storage", { key: refs, newValue })),
            );
          }
          await answer(true);
          expect(mock.createThread.mock.calls[0]?.[0]?.prompt).not.toContain("thr_b");
          expect(JSON.parse(window.localStorage.getItem(refs) ?? "[]")).toEqual([chip("thr_b")]);
          resetReferenceMemory();
          expect(readReferences(refs)).toEqual([chip("thr_b")]);
        },
      );

      it.each(["words", "a file only", "a chip only"])(
        "keeps a pull request apart when another tab put %s there under the open box",
        async (what) => {
          const theirs = contents[what] ?? { ...nothing, text: "their words" };
          const view = render(<NewThreadView />);
          await waitFor(() => expect(textarea().disabled).toBe(false));
          // An edit waits here: what is there now is not to be read over it.
          if (what === "words") fireEvent.change(textarea(), { target: { value: "typed" } });
          await new Promise((resolve) => setTimeout(resolve, 5));
          tab.takeDraft(here, tab.readSlot(here));
          tab.putDraft(here, theirs);
          const next = { text: "Look at 7.", pull: pr(7) };
          for (const aside of [{ aside: true as const }, {}]) {
            mock.pushToast.mockClear();
            mock.state.ui.newThreadPreset = {
              host: "host_a",
              workspace: folder,
              carry: next,
              ...aside,
            };
            view.rerender(<NewThreadView />);
            expect(toasts()).toEqual([inAnotherWindow]);
          }
          flushDrafts();
          expect(tab.readSlot(here).draft).toEqual(theirs);
          expect(stashed()).toEqual([
            { ...nothing, ...next },
            { ...nothing, ...next },
          ]);
        },
      );

      it("keeps a refused start apart from what another tab put there", async () => {
        putDraft(here, contents["text only"] as Draft);
        await show();
        await background();
        tab.putDraft(here, OTHER);
        await answer(false);
        expect(toasts().at(-1)).toEqual(inAnotherWindow);
        expect(stashed()).toEqual([contents["text only"]]);
        await otherIsWhole();
      });

      it("closes a recall for a refused draft without words", async () => {
        const alone = contents["a file only"] as Draft;
        putDraft(here, alone);
        await show();
        await background();
        mock.state.threads = {
          thr_1: {
            thread_id: "thr_1",
            host: "host_a",
            workspace_path: folder,
            last_activity: "2026-01-01T00:00:00.000Z",
          },
        };
        mock.state.logs = {
          thr_1: {
            turns: [{ items: [{ kind: "message", role: "user", itemId: "i", text: "earlier" }] }],
            pending: [],
          },
        };
        fireEvent.keyDown(textarea(), { key: "ArrowUp" });
        expect(textarea().value).toBe("earlier");
        await answer(false);
        expect(textarea().value).toBe("");
        expect(draft()).toEqual(alone);
        mock.state.threads = {};
        mock.state.logs = {};
      });

      describe("a share whose files are still being read", () => {
        const picked = { host: "host_a", workspace: folder };
        let read: () => void = () => undefined;
        const bridge = {
          pending: async () => ({
            shares: [
              {
                id: "s1",
                text: "a note",
                files: [{ key: 0, name: "log.txt", mime: "text/plain", size: 3 }],
                leftOut: 0,
              },
            ],
            refused: 0,
          }),
          read: () =>
            new Promise<File>((resolve) => {
              read = () => resolve(new File(["abc"], "log.txt", { type: "text/plain" }));
            }),
          wordsDone: vi.fn(async () => undefined),
          fileDone: vi.fn(async () => undefined),
          discard: vi.fn(async () => undefined),
        };
        const blob = { id: "e".repeat(64), name: "log.txt", mime: "text/plain", size: 3 };
        /** The project is picked, and the share is not read yet. */
        const pickFor = async () => {
          resetShareFlow();
          resetCaptureSlots();
          bridge.wordsDone.mockClear();
          bridge.fileDone.mockClear();
          const binary = new Set<(data: ArrayBuffer) => void>();
          // A client of its own: what listens to a connection is kept with it.
          mock.client = Object.assign(
            { ...mock.client },
            {
              getSnapshot: () => ({ status: "online" }),
              onBinary: (listener: (data: ArrayBuffer) => void) => {
                binary.add(listener);
                return () => binary.delete(listener);
              },
              sendBinary: (frame: Uint8Array) => {
                const ack = new Uint8Array(16);
                ack.set(frame.subarray(0, 16));
                ack[3] = 5;
                queueMicrotask(() => {
                  for (const listener of binary) listener(ack.buffer);
                });
              },
            },
          );
          mock.request.mockImplementation(async (body) =>
            (body as { type: string }).type === "begin_upload"
              ? {
                  type: "upload_started",
                  upload: { upload_id: "u", stream_id: 7, chunk_size: 65_536 },
                }
              : {
                  type: "upload_committed",
                  blob: { ...blob, created_at: "", has_thumbnail: false },
                },
          );
          mock.openNewThread.mockImplementation(() => chooserOpened());
          mock.state.ui.newThreadPreset = picked;
          // One computer, before any is in front: its own host can start.
          mock.state.focus = null;
          const done = receiveShares(bridge as never);
          await act(async () => undefined);
          const view = render(<NewThreadView />);
          await waitFor(() => expect(activeCaptureSlot()).toMatchObject({ ready: true }));
          reportChooser({ kind: "picked", selection: picked });
          await act(async () => undefined);
          return { view, done };
        };
        const client = mock.client;
        afterEach(() => {
          mock.state.focus = "local";
          mock.client = client;
        });
        const land = async (done: Promise<void>) => {
          read();
          await act(async () => done);
        };
        const share = { ...nothing, text: "a note", attachments: [{ ...blob, local_path: "" }] };

        const inStash = "What you shared is in the stash of the project you picked";

        it("joins the draft that was there, with what was typed since", async () => {
          putDraft(here, contents["text only"] as Draft);
          const { done } = await pickFor();
          fireEvent.change(textarea(), { target: { value: "words, and more" } });
          expect(draft().attachments).toEqual([]);
          await land(done);
          expect(textarea().value).toBe("words, and more\n\na note");
          await waitFor(() => expect(draft().attachments).toEqual(share.attachments));
          await waitFor(() => expect(bridge.fileDone).toHaveBeenCalled());
          expect(bridge.wordsDone).toHaveBeenCalled();
          expect(stashed()).toEqual([]);
        });

        it.each([
          ["stashed", async () => putDraft(here, mine), nothing],
          ["replaced by a stashed one", async () => void pushStash(key, { ...mine, at: 1 }), mine],
        ])("goes to the stash when the draft there was %s", async (_what, before, after) => {
          await before();
          const { done } = await pickFor();
          await chord();
          expect(draft()).toEqual(after);
          await land(done);
          await waitFor(() => expect(stashed().at(-1)).toEqual(share));
          expect(draft()).toEqual(after);
          expect(toasts().at(-1)).toBe(inStash);
          await waitFor(() => expect(bridge.fileDone).toHaveBeenCalledOnce());
          expect(bridge.wordsDone).toHaveBeenCalledOnce();
        });

        it("goes to the stash when another tab changed the draft", async () => {
          const { done } = await pickFor();
          tab.putDraft(here, OTHER);
          await land(done);
          await waitFor(() => expect(stashed()).toEqual([share]));
          expect(toasts().at(-1)).toEqual(inAnotherWindow);
          expect(tab.readSlot(here).draft).toEqual(OTHER);
        });

        it("stays out of a pull request that was opened in the project since", async () => {
          const { view, done } = await pickFor();
          const next = { text: "Look at 8.", pull: pr(8) };
          mock.state.ui.newThreadPreset = { ...picked, carry: next, aside: true };
          view.rerender(<NewThreadView />);
          await land(done);
          await waitFor(() => expect(stashed()).toEqual([share]));
          expect(draft()).toEqual({ ...nothing, ...next });
          expect(textarea().value).toBe("Look at 8.");
        });

        it("is in the draft of the project when the person went on elsewhere", async () => {
          const { view, done } = await pickFor();
          view.unmount();
          await land(done);
          await waitFor(() => expect(draft()).toEqual(share));
          await show();
          expect(textarea().value).toBe("a note");
        });
      });
    });

    it("sends a start saved before a reload, and takes its chips out of the draft too", async () => {
      const mine = contents.everything as Draft;
      putDraft(here, mine);
      await show();
      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      const saved = readPendingDraftStart("host_a", folder);
      await answer(false);
      if (saved) writePendingDraftStart(saved);
      await show();
      fireEvent.click(await screen.findByRole("button", { name: "Check on the earlier start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(2));
      await answer(true);
      expect(draft()).toEqual(nothing);
    });

    it("replaces the button's own untouched prompt, and leaves one that is starting", async () => {
      const prompt = "Look at this pull request.";
      await bring({ text: prompt, pull: pr(7) }, true);
      await bring({ text: prompt, pull: pr(8) }, true);
      await bring({ text: prompt, pull: pr(8, "newer") }, true);
      expect(draft()).toEqual({ ...nothing, text: prompt, pull: pr(8, "newer") });
      expect(stashed()).toEqual([]);
      expect(toasts()).toEqual([]);

      fireEvent.click(screen.getByRole("button", { name: "Start" }));
      await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
      await bring({ text: prompt, pull: pr(9) }, true);
      expect(draft().pull).toEqual(pr(8, "newer"));
      expect(stashed()).toEqual([]);
      expect(toasts()).toEqual([expect.stringContaining("still starting")]);
      await answer(true);
    });
  });

  describe("a window capture with no draft on screen (ADR-154)", () => {
    /** Tells the store's subscribers that the state changed. */
    const changed = () => {
      for (const listener of [...mock.storeListeners]) listener();
    };

    /** The shell's side of one finished capture, id 7. */
    function shell(): WindowCaptureBridge {
      return {
        take: vi.fn(async (id: number) =>
          id === 7
            ? {
                id,
                app_name: "Terminal",
                window_title: "build",
                app_text: { state: "off" },
                image_bytes: 4,
              }
            : null,
        ),
        image: vi.fn(async () => new Uint8Array([0x89, 0x50, 0x4e, 0x47]).buffer),
      } as unknown as WindowCaptureBridge;
    }

    /**
     * A capture starts on another app's window and finishes; the chooser
     * opens. `ready` settles once the capture is attached or given up.
     */
    async function captureWithNoDraft(
      bridge: WindowCaptureBridge,
    ): Promise<{ ready: Promise<void> }> {
      await handleCaptureEvent({ phase: "started", id: 7 }, bridge);
      const ready = handleCaptureEvent({ phase: "ready", id: 7 }, bridge);
      await waitFor(() => expect(mock.state.ui.newThreadChooserOpen).toBe(true));
      return { ready };
    }

    beforeEach(() => {
      resetCaptureFlow();
      resetCaptureSlots();
      mock.addAttachmentFiles.mockClear();
      mock.storeListeners.clear();
      // Settings is on screen: no draft, no chooser.
      mock.state.ui.newThreadOpen = false;
      mock.state.ui.newThreadPreset = null;
      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      mock.openNewThread.mockImplementation(() => {
        chooserOpened();
        mock.state.ui.newThreadChooserOpen = true;
        changed();
      });
    });

    afterEach(() => {
      resetCaptureFlow();
      resetCaptureSlots();
    });

    it("waits through the picked draft's disabled first slot and attaches to that project", async () => {
      // No host has answered yet, so the draft opens without one.
      mock.state.hosts = {};
      mock.state.localHostId = null;
      const view = render(<NewThreadView />);
      const bridge = shell();
      const { ready } = await captureWithNoDraft(bridge);

      // The person picks ~/site in the chooser; the draft opens for it.
      Object.assign(mock.state.ui, {
        newThreadOpen: true,
        newThreadChooserOpen: false,
        newThreadPreset: { host: "host_a", workspace: "~/site" },
      });
      reportChooser({ kind: "picked", selection: mock.state.ui.newThreadPreset as object });
      changed();
      view.rerender(<NewThreadView />);
      await act(async () => undefined);
      // Its first slot cannot take files: the capture keeps waiting.
      expect(activeCaptureSlot()).toMatchObject({ enabled: false, ready: false });
      expect(mock.addAttachmentFiles).not.toHaveBeenCalled();

      mock.state.hosts = { host_a: host("host_a", "atlas") };
      mock.state.localHostId = "host_a";
      view.rerender(<NewThreadView />);
      await ready;

      expect(mock.addAttachmentFiles).toHaveBeenCalledTimes(1);
      const [trayKey, files, client] = mock.addAttachmentFiles.mock.calls[0] ?? [];
      expect(trayKey).toBe(newThreadTrayKey("host_a", "~/site"));
      expect((files as File[]).map((file) => file.name)).toEqual(["Terminal – build.png"]);
      expect(client).toBe(mock.client);
    });

    it("takes a share's words under the draft's own, and starts nothing (ADR-270)", async () => {
      writeNewThreadDraft("host_a", "~/site", "Fix this:");
      Object.assign(mock.state.ui, {
        newThreadOpen: true,
        newThreadPreset: { host: "host_a", workspace: "~/site" },
      });
      render(<NewThreadView />);
      await waitFor(() => expect(activeCaptureSlot()).toMatchObject({ ready: true }));
      act(() => void shareWords("https://x.dev"));
      expect(readNewThreadDraft("host_a", "~/site")).toBe("Fix this:\n\nhttps://x.dev");
      expect(screen.getByDisplayValue(/https:\/\/x\.dev/)).toBeTruthy();
      expect(mock.createThread).not.toHaveBeenCalled();
    });

    describe("a share's words in a storage that refuses them (ADR-270)", () => {
      const slot = ["host_a", "~/site"] as const;
      const key = stashKey("new-thread", ...slot);
      const state = { full: true };
      let quota: { mockRestore: () => void };
      let done = vi.fn();
      const stash = () => fireEvent.keyDown(textarea(), { key: "s", code: "KeyS", ctrlKey: true });
      const background = () =>
        fireEvent.keyDown(textarea(), { key: "Enter", code: "Enter", ctrlKey: true, altKey: true });
      const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve)));
      /** What an app that is killed now finds when it starts again. */
      const afterAKill = () => [
        createDraftStore(window.localStorage).readNewThreadDraft(...slot),
        ...parseStashes(window.localStorage.getItem(key)).map((entry) => entry.text),
      ];
      let answer: (started: boolean) => void = () => undefined;

      beforeEach(async () => {
        Object.assign(mock.state.ui, {
          newThreadOpen: true,
          newThreadPreset: { host: slot[0], workspace: slot[1] },
        });
        mock.createThread.mockImplementation(
          () =>
            new Promise((resolve) => {
              answer = resolve;
            }),
        );
        state.full = true;
        const setItem = Storage.prototype.setItem;
        quota = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
          this: Storage,
          name: string,
          value: string,
        ) {
          if (state.full && value.includes("a note")) {
            throw new DOMException("full", "QuotaExceededError");
          }
          setItem.call(this, name, value);
        });
        render(<NewThreadView />);
        await waitFor(() => expect(activeCaptureSlot()).toMatchObject({ ready: true }));
        done = vi.fn();
        await act(async () => void shareWords("a note").then(done));
        expect(textarea().value).toBe("a note");
        expect(done).not.toHaveBeenCalled();
      });
      afterEach(() => quota.mockRestore());

      it("are not given up by a stash that did not happen, and once by one that did", async () => {
        stash();
        await settle();
        expect(textarea().value).toBe("a note");
        expect(done).not.toHaveBeenCalled();
        expect(afterAKill()).toEqual([""]);

        state.full = false;
        stash();
        await settle();
        expect(textarea().value).toBe("");
        expect(done).toHaveBeenCalledOnce();
        expect(afterAKill()).toEqual(["", "a note"]);
        stash();
        flushDrafts();
        await settle();
        expect(done).toHaveBeenCalledOnce();
        expect(afterAKill()).toEqual(["a note"]);
      });

      it("are sent once the daemon took the start, not when it was asked", async () => {
        background();
        await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
        // The next task's text, which storage takes, says nothing about them.
        fireEvent.change(textarea(), { target: { value: "the next task" } });
        flushDrafts();
        await settle();
        expect(done).not.toHaveBeenCalled();
        await act(async () => answer(true));
        await settle();
        expect(done).toHaveBeenCalledOnce();
        expect(textarea().value).toBe("the next task");
      });

      it("wait on when a refused start puts them back in the draft", async () => {
        background();
        await waitFor(() => expect(mock.createThread).toHaveBeenCalledTimes(1));
        await act(async () => answer(false));
        await settle();
        expect(textarea().value).toBe("a note");
        expect(done).not.toHaveBeenCalled();
        expect(afterAKill()).toEqual([""]);
        state.full = false;
        flushDrafts();
        await settle();
        expect(done).toHaveBeenCalledOnce();
        expect(afterAKill()).toEqual(["a note"]);
      });

      it("wait on in a stash that storage does not take, and are given up when it does", async () => {
        background();
        await waitFor(() => expect(mock.createThread).toHaveBeenCalled());
        fireEvent.change(textarea(), { target: { value: "newer" } });
        await act(async () => answer(false));
        await settle();
        expect(textarea().value).toBe("newer");
        expect(readStashes(key)).toMatchObject([{ text: "a note" }]);
        expect(mock.pushToast).toHaveBeenLastCalledWith(
          expect.objectContaining({
            title: expect.stringContaining("in this draft's stash"),
            description: expect.stringContaining("full or blocked"),
          }),
        );
        expect(done).not.toHaveBeenCalled();
        flushDrafts();
        expect(afterAKill()).toEqual(["newer"]);
        // Brought back into the box, they are as unsaved as before.
        fireEvent.change(textarea(), { target: { value: "" } });
        stash();
        expect(textarea().value).toBe("a note");
        await settle();
        expect(done).not.toHaveBeenCalled();
        state.full = false;
        flushDrafts();
        await settle();
        expect(done).toHaveBeenCalledOnce();
        expect(afterAKill()).toEqual(["a note"]);
      });

      it("are given up by the person who empties the box", async () => {
        fireEvent.change(textarea(), { target: { value: "" } });
        await settle();
        expect(done).toHaveBeenCalledOnce();
      });
    });

    it("ignores a thread's composer that takes the screen while the chooser is open", async () => {
      const view = render(<NewThreadView />);
      const { ready } = await captureWithNoDraft(shell());
      // A thread opens underneath (a notification click): its composer registers.
      const thread = registerCaptureSlot({
        trayKey: "thread-tray",
        host: "host_a",
        enabled: true,
        reason: null,
      });
      expect(mock.addAttachmentFiles).not.toHaveBeenCalled();

      Object.assign(mock.state.ui, {
        newThreadOpen: true,
        newThreadChooserOpen: false,
        newThreadPreset: { host: "host_a", workspace: "~/site" },
      });
      reportChooser({ kind: "picked", selection: mock.state.ui.newThreadPreset as object });
      changed();
      view.rerender(<NewThreadView />);
      await ready;
      thread();
      expect(mock.addAttachmentFiles.mock.calls.map((call) => call[0])).toEqual([
        newThreadTrayKey("host_a", "~/site"),
      ]);
    });

    it("attaches nothing after Escape, even to a draft opened within two minutes", async () => {
      const view = render(<NewThreadView />);
      const { ready } = await captureWithNoDraft(shell());

      // Escape closes the chooser without a pick.
      reportChooser({ kind: "dismissed" });
      mock.state.ui.newThreadChooserOpen = false;
      changed();
      await ready;
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Capture not attached",
          description: "The project chooser closed without a pick.",
        }),
      );

      // A minute later the person opens an unrelated draft.
      Object.assign(mock.state.ui, {
        newThreadOpen: true,
        newThreadPreset: { host: "host_a", workspace: "~/private" },
      });
      changed();
      view.rerender(<NewThreadView />);
      await waitFor(() => expect(activeCaptureSlot()).toMatchObject({ enabled: true }));
      expect(mock.addAttachmentFiles).not.toHaveBeenCalled();
    });

    it("attaches nothing when capture is turned off while the chooser is open", async () => {
      const view = render(<NewThreadView />);
      const bridge = shell();
      const { ready } = await captureWithNoDraft(bridge);
      await handleCaptureEvent({ phase: "revoked", capture: true, text: true }, bridge);
      await ready;
      Object.assign(mock.state.ui, {
        newThreadOpen: true,
        newThreadChooserOpen: false,
        newThreadPreset: { host: "host_a", workspace: "~/site" },
      });
      reportChooser({ kind: "picked", selection: mock.state.ui.newThreadPreset as object });
      changed();
      view.rerender(<NewThreadView />);
      await waitFor(() => expect(activeCaptureSlot()).toMatchObject({ enabled: true }));
      expect(mock.addAttachmentFiles).not.toHaveBeenCalled();
      expect(mock.pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ description: "Window capture was turned off." }),
      );
    });
  });
});
