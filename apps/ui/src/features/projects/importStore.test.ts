import { beforeEach, describe, expect, it, vi } from "vitest";

import type { ImportProgress, ImportProject, ImportScan } from "@/gen";

const { request } = vi.hoisted(() => ({ request: vi.fn() }));
// Each computer's own client; one not listed answers through `request`.
const clients = vi.hoisted(
  () => ({}) as Record<string, { request: (...args: unknown[]) => unknown }>,
);
const { loadProjects } = vi.hoisted(() => ({ loadProjects: vi.fn() }));
const local = vi.hoisted(() => ({ host: "host_local" as string | null }));
const pushToast = vi.hoisted(() => vi.fn());
/** Handshake listeners (`onMachineReady`); `handshake` plays one computer's. */
const ready = vi.hoisted(() => new Set<(key: string) => void>());
const handshake = (key: string) => {
  for (const listener of ready) listener(key);
};

/** Submission ids handed out so far; the mock numbers them `sub_1`, `sub_2`, ... */
const submissions = vi.hoisted(() => ({ count: 0 }));

vi.mock("@/lib/store/appStore", () => ({
  machineRef: (key?: string | null) => ({
    machine: key ?? "local",
    client: clients[key ?? "local"] ?? { request },
  }),
  frontMachine: () => "local",
  getState: () => ({ localHostId: local.host }),
  sliceFor: () => ({ localHostId: local.host }),
  pushToast,
  newStartId: () => `sub_${++submissions.count}`,
  onMachineReady: (listener: (key: string) => void) => {
    ready.add(listener);
    return () => ready.delete(listener);
  },
}));

vi.mock("./store", () => ({ loadProjects }));

import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { emitImportFrame, setFrameFront, setFrameMachine } from "@/lib/client/frames";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { tellThreadsForgotten } from "@/lib/store/cache/forgotten";

import {
  applyImportEvent,
  detachImport,
  getImportState,
  importErrorText,
  loadImportScan,
  resetImportStoreForTests,
  selectAllImportProjects,
  selectNoImportProjects,
  setReviewAll,
  startImport,
  toggleImportProject,
  visibleProjects,
} from "./importStore";

await ensureNamespaces(["dialogs"]);

function project(overrides: Partial<ImportProject> = {}): ImportProject {
  return {
    key: "path:/home/me/api",
    path: "/home/me/api",
    name: "api",
    git: true,
    last_active: "2026-11-20T10:00:00Z",
    conversations: 4,
    importable: 4,
    recommended: true,
    ...overrides,
  };
}

function scan(): ImportScan {
  return {
    projects: [
      project(),
      project({
        key: "path:/home/me/other",
        path: "/home/me/other",
        name: "other",
        git: false,
        conversations: 1,
        importable: 1,
        recommended: false,
      }),
      project({
        key: "github:acme/docs",
        path: "/home/me/docs",
        name: "acme/docs",
        conversations: 2,
        importable: 0,
        recommended: false,
      }),
    ],
    warnings: [],
    scanned_at: "2026-11-20T10:00:00Z",
  };
}

function run(patch: Partial<ImportProgress> = {}): ImportProgress {
  return {
    import_id: "imp_1",
    running: true,
    projects_done: 0,
    projects_total: 1,
    conversations_done: 0,
    conversations_total: 4,
    imported: 0,
    skipped: 0,
    failed: 0,
    current_project: "api",
    warnings: [],
    finished_at: null,
    ...patch,
  };
}

const ended = (patch: Partial<ImportProgress> = {}) =>
  run({
    running: false,
    projects_done: 1,
    conversations_done: 4,
    imported: 4,
    current_project: null,
    finished_at: "2026-11-20T10:00:02Z",
    ...patch,
  });

function later<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

beforeEach(() => {
  resetImportStoreForTests();
  request.mockReset();
  loadProjects.mockReset();
  pushToast.mockReset();
  setFrameMachine(null);
  setFrameFront(null);
  for (const key of Object.keys(clients)) delete clients[key];
});

describe("import discovery", () => {
  it("checks only recommended projects and can review everything", async () => {
    request.mockResolvedValueOnce({ type: "session_imports", scan: scan() });
    await loadImportScan();
    expect(request).toHaveBeenCalledWith(
      { type: "scan_session_imports", host: "host_local" },
      { timeoutMs: 60_000 },
    );
    expect(getImportState().selected).toEqual(["path:/home/me/api"]);
    expect(visibleProjects(getImportState().scan, false)).toHaveLength(1);

    setReviewAll(true);
    expect(visibleProjects(getImportState().scan, true)).toHaveLength(3);
  });

  it("selects and clears every importable project in the current view", () => {
    resetImportStoreForTests({ scan: scan(), reviewAll: true });
    selectAllImportProjects();
    expect(getImportState().selected).toEqual(["path:/home/me/api", "path:/home/me/other"]);
    selectNoImportProjects();
    expect(getImportState().selected).toEqual([]);
  });

  it("toggles one project without touching the others", () => {
    resetImportStoreForTests({ scan: scan(), reviewAll: true });
    toggleImportProject("path:/home/me/other");
    expect(getImportState().selected).toEqual(["path:/home/me/other"]);
    toggleImportProject("path:/home/me/other");
    expect(getImportState().selected).toEqual([]);
  });

  it("shows an honest error when the scan fails", async () => {
    request.mockRejectedValueOnce(new Error("the daemon refused the scan"));
    await loadImportScan();
    expect(getImportState().error?.message).toBe("the daemon refused the scan");
    expect(importErrorText(getImportState().error ?? clientProto("internal", "unexpected"))).toBe(
      "the daemon refused the scan Try again. If this keeps happening, open the connection details in the status bar.",
    );
    expect(getImportState().scan).toBeNull();
  });

  it("keeps a missing host as a kind and words it in the active language", async () => {
    local.host = null;
    try {
      await loadImportScan();
      const error = getImportState().error;
      expect(error).toMatchObject({ code: "unsupported", client: { kind: "noHost" } });
      await setLocalePreference("es");
      expect(importErrorText(error ?? clientProto("internal", "unexpected"))).toBe(
        "El daemon aún no ha informado de su host. Espera a que la barra de estado indique que está en línea y vuelve a intentarlo.",
      );
    } finally {
      await setLocalePreference("system");
      local.host = "host_local";
    }
  });
});

describe("import progress", () => {
  it("starts the selected projects and tracks the run", async () => {
    resetImportStoreForTests({
      machine: "local",
      scan: scan(),
      selected: ["path:/home/me/api"],
    });
    const progress = {
      import_id: "imp_1",
      running: true,
      projects_done: 0,
      projects_total: 1,
      conversations_done: 0,
      conversations_total: 4,
      imported: 0,
      skipped: 0,
      failed: 0,
      current_project: "api",
      warnings: [],
      finished_at: null,
    };
    request.mockResolvedValueOnce({ type: "session_import_status", progress });
    await startImport();
    expect(request).toHaveBeenCalledWith(
      {
        type: "import_sessions",
        host: "host_local",
        projects: ["path:/home/me/api"],
        submission_id: expect.stringMatching(/^sub_/),
      },
      { timeoutMs: 60_000 },
    );
    expect(getImportState().progress?.import_id).toBe("imp_1");
  });

  it("counts imported, skipped and failed conversations", () => {
    resetImportStoreForTests({ machine: "local", progress: run() });
    applyImportEvent(
      {
        import_id: "imp_1",
        running: true,
        projects_done: 1,
        projects_total: 2,
        conversations_done: 3,
        conversations_total: 8,
        imported: 2,
        skipped: 1,
        failed: 0,
        current_project: "api",
        warnings: ["one transcript was too large"],
        finished_at: null,
      },
      "local",
    );
    const state = getImportState();
    expect(state.progress?.imported).toBe(2);
    expect(state.progress?.skipped).toBe(1);
    expect(state.progress?.warnings).toHaveLength(1);
  });

  it("refreshes the list when a run finishes", async () => {
    resetImportStoreForTests({ machine: "local", progress: run() });
    request.mockResolvedValue({ type: "session_imports", scan: scan() });
    applyImportEvent(run(), "local");
    applyImportEvent(ended({ imported: 1 }), "local");
    // Forced: a list asked before the import ended would miss its projects.
    await vi.waitFor(() => expect(loadProjects).toHaveBeenCalledWith("local", { force: true }));
    expect(getImportState().progress?.running).toBe(false);
  });

  it("keeps the scan's warnings for the panel", async () => {
    const withWarnings = scan();
    withWarnings.warnings = [
      "api holds more than 4 GiB of transcripts; older conversations were not scanned.",
    ];
    request.mockResolvedValueOnce({ type: "session_imports", scan: withWarnings });
    await loadImportScan();
    expect(getImportState().scan?.warnings).toEqual([
      "api holds more than 4 GiB of transcripts; older conversations were not scanned.",
    ]);
  });
});

describe("import on the dialog's computer (ADR-134)", () => {
  function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => {
      resolve = done;
    });
    return { promise, resolve };
  }

  it("reads the newly chosen computer's sessions, drops the slower one's answer and imports there", async () => {
    const macScan = deferred<unknown>();
    const mac = vi.fn().mockReturnValueOnce(macScan.promise);
    const studioScan = scan();
    studioScan.projects = [
      project({ key: "path:/srv/studio-api", path: "/srv/studio-api", name: "studio-api" }),
    ];
    const studio = vi.fn().mockResolvedValueOnce({ type: "session_imports", scan: studioScan });
    clients.mac = { request: mac };
    clients.studio = { request: studio };

    // Import opened on the Mac; the dialog moves to the Studio before it answers.
    const onMac = loadImportScan("mac");
    expect(getImportState().machine).toBe("mac");
    await loadImportScan("studio");
    expect(getImportState().machine).toBe("studio");
    expect(getImportState().selected).toEqual(["path:/srv/studio-api"]);

    // The Mac's late answer belongs to a scan the Studio's superseded.
    macScan.resolve({ type: "session_imports", scan: scan() });
    await onMac;
    expect(getImportState().scan?.projects.map((entry) => entry.name)).toEqual(["studio-api"]);
    expect(getImportState().selected).toEqual(["path:/srv/studio-api"]);
    expect(mac).toHaveBeenCalledTimes(1);

    studio.mockResolvedValueOnce({
      type: "session_import_status",
      progress: {
        import_id: "imp_s",
        running: true,
        projects_done: 0,
        projects_total: 1,
        conversations_done: 0,
        conversations_total: 4,
        imported: 0,
        skipped: 0,
        failed: 0,
        current_project: "studio-api",
        warnings: [],
        finished_at: null,
      },
    });
    await startImport();
    expect(studio).toHaveBeenLastCalledWith(
      {
        type: "import_sessions",
        host: "host_local",
        projects: ["path:/srv/studio-api"],
        submission_id: expect.stringMatching(/^sub_/),
      },
      { timeoutMs: 60_000 },
    );
    expect(mac).toHaveBeenCalledTimes(1);
    expect(getImportState().progress?.import_id).toBe("imp_s");
  });

  it("clears one computer's selection and run when the dialog moves to another", async () => {
    resetImportStoreForTests({
      machine: "mac",
      scan: scan(),
      selected: ["path:/home/me/api"],
    });
    clients.studio = { request: vi.fn(() => new Promise(() => {})) };
    void loadImportScan("studio");
    expect(getImportState()).toMatchObject({
      machine: "studio",
      scan: null,
      selected: [],
      progress: null,
    });
  });

  it("ignores another computer's progress frames", () => {
    resetImportStoreForTests({ machine: "studio", progress: run({ import_id: "imp_s" }) });
    applyImportEvent(
      {
        import_id: "imp_mac",
        running: true,
        projects_done: 0,
        projects_total: 1,
        conversations_done: 1,
        conversations_total: 2,
        imported: 1,
        skipped: 0,
        failed: 0,
        current_project: "api",
        warnings: [],
        finished_at: null,
      },
      "mac",
    );
    expect(getImportState().progress?.import_id).toBe("imp_s");
  });
});

describe("an import's end, on every computer (ADR-134)", () => {
  it("refreshes a background computer's projects when its run ends, with no dialog showing it", () => {
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    // The Mac is in front: only its frames pass the front-only filter.
    setFrameFront((source) => source !== studioClient);
    emitImportFrame(studioClient, { progress: run() });
    emitImportFrame(studioClient, { progress: ended() });
    expect(loadProjects).toHaveBeenCalledWith("studio", { force: true });
    // Not started here: no toast.
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("ends a run started here in a toast once its dialog closed, and no later dialog shows it", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    expect(getImportState().progress?.import_id).toBe("imp_1");
    detachImport();
    expect(getImportState().progress).toBeNull();
    // A new dialog on the same computer reads its scan, not the run.
    request.mockResolvedValueOnce({ type: "session_imports", scan: scan() });
    await loadImportScan("local");
    applyImportEvent(run({ conversations_done: 2 }), "local");
    expect(getImportState().progress).toBeNull();
    applyImportEvent(ended(), "local");
    expect(getImportState().progress).toBeNull();
    expect(loadProjects).toHaveBeenCalledWith("local", { force: true });
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations.", variant: "success" }),
    );
  });

  it("takes a run's end that beat its start's reply as the end", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    let answer: (value: unknown) => void = () => undefined;
    request.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const started = startImport();
    detachImport();
    applyImportEvent(run(), "local");
    applyImportEvent(ended(), "local");
    answer({ type: "session_import_status", progress: run() });
    await started;
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations." }),
    );
    // Its computer's projects are read again once for the run.
    expect(loadProjects).toHaveBeenCalledTimes(1);
  });

  it("ends a run whose ending frame was missed once its computer reconnects, once", async () => {
    const studio = vi.fn();
    clients.studio = { request: studio };
    resetImportStoreForTests({ machine: "studio", scan: scan(), selected: ["path:/home/me/api"] });
    studio.mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    detachImport();
    // The Studio's connection dropped while the run ended; it comes back.
    studio.mockResolvedValueOnce({ type: "session_import_status", progress: ended() });
    handshake("studio");
    await vi.waitFor(() => expect(pushToast).toHaveBeenCalledTimes(1));
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations." }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledWith("studio", { force: true });
    // Nothing is followed there any more: the next handshake asks nothing.
    studio.mockClear();
    handshake("studio");
    expect(studio).not.toHaveBeenCalled();
  });

  it("drops a run its computer's restarted daemon no longer has, out of the dialog", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    expect(getImportState().progress?.running).toBe(true);
    request.mockResolvedValueOnce({ type: "session_import_status", progress: null });
    handshake("local");
    await vi.waitFor(() => expect(getImportState().progress).toBeNull());
    expect(pushToast).not.toHaveBeenCalled();
    // A late frame of the lost run says nothing either.
    applyImportEvent(ended(), "local");
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("refreshes projects once when a run's end beats its start's reply in an open dialog", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    const reply = later<unknown>();
    request.mockReturnValueOnce(reply.promise);
    const started = startImport();
    applyImportEvent(ended(), "local");
    request.mockResolvedValueOnce({ type: "session_imports", scan: scan() });
    reply.resolve({ type: "session_import_status", progress: run() });
    await started;
    expect(getImportState().progress?.running).toBe(false);
    expect(loadProjects).toHaveBeenCalledTimes(1);
    // A repeated end frame changes nothing.
    applyImportEvent(ended(), "local");
    expect(loadProjects).toHaveBeenCalledTimes(1);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("ends a run in one toast once the dialog moved to another computer and back (ADR-134 rule 4)", async () => {
    const mac = vi.fn();
    const studio = vi.fn();
    clients.mac = { request: mac };
    clients.studio = { request: studio };
    resetImportStoreForTests({ machine: "mac", scan: scan(), selected: ["path:/home/me/api"] });
    mac.mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    expect(getImportState().progress?.running).toBe(true);
    // The dialog moves to the Studio (detached on the change) and back to
    // the Mac, whose run still goes on there.
    detachImport();
    studio.mockResolvedValueOnce({ type: "session_imports", scan: scan() });
    await loadImportScan("studio");
    mac.mockResolvedValueOnce({ type: "session_imports", scan: scan() });
    await loadImportScan("mac");
    expect(getImportState().progress).toBeNull();
    expect(getImportState().starting).toBe(false);
    applyImportEvent(run({ conversations_done: 2 }), "mac");
    expect(getImportState().progress).toBeNull();
    applyImportEvent(ended(), "mac");
    applyImportEvent(ended(), "mac");
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations.", variant: "success" }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledWith("mac", { force: true });
  });
});

describe("a start whose reply never came (ADR-134 rule 2)", () => {
  // The connection closed after the start was written; the daemon took it.
  const dropped = () => new ReinRequestError(clientProto("internal", "closed"));
  // While the Studio is away, its status can't be asked.
  const away = () => new ReinRequestError(clientProto("internal", "notConnected"));
  /** The submission id the last import start sent through `client`. */
  const sent = (client: ReturnType<typeof vi.fn>): string => {
    const starts = client.mock.calls
      .map(([body]) => body as { type: string; submission_id?: string })
      .filter((body) => body.type === "import_sessions");
    const id = starts.at(-1)?.submission_id;
    if (!id) throw new Error("no import start sent a submission id");
    return id;
  };

  it("sends a new submission id with every start", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    const first = sent(request);
    detachImport();
    request.mockResolvedValueOnce({
      type: "session_import_status",
      progress: run({ import_id: "imp_2" }),
    });
    await startImport();
    expect(first).toMatch(/^sub_/);
    expect(sent(request)).not.toBe(first);
  });

  it("takes the run that echoes its submission id on reconnecting, and ends it in one notice", async () => {
    const studio = vi.fn();
    clients.studio = { request: studio };
    resetImportStoreForTests({ machine: "studio", scan: scan(), selected: ["path:/home/me/api"] });
    studio.mockRejectedValueOnce(dropped()).mockRejectedValueOnce(away());
    const started = startImport();
    await vi.waitFor(() => expect(studio).toHaveBeenCalledTimes(2));
    // Nothing is said yet: the start may be running there.
    expect(pushToast).not.toHaveBeenCalled();
    expect(getImportState().starting).toBe(true);
    // The person sends the dialog to the background.
    detachImport();

    const ours = sent(studio);
    studio.mockResolvedValueOnce({
      type: "session_import_status",
      progress: run({ import_id: "imp_studio", submission_id: ours }),
    });
    handshake("studio");
    await started;
    expect(pushToast).not.toHaveBeenCalled();
    applyImportEvent(run({ import_id: "imp_studio", conversations_done: 2 }), "studio");
    applyImportEvent(ended({ import_id: "imp_studio" }), "studio");
    applyImportEvent(ended({ import_id: "imp_studio" }), "studio");
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations.", variant: "success" }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledWith("studio", { force: true });
    // Taken once: the next handshake follows nothing there.
    studio.mockClear();
    handshake("studio");
    expect(studio).not.toHaveBeenCalled();
  });

  it("shows the taken run in the dialog that sent it", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockRejectedValueOnce(dropped()).mockImplementationOnce(async () => ({
      type: "session_import_status",
      progress: run({ submission_id: sent(request) }),
    }));
    await startImport();
    expect(getImportState().starting).toBe(false);
    expect(getImportState().progress?.import_id).toBe("imp_1");
    expect(pushToast).not.toHaveBeenCalled();
  });

  it("takes its run that ended unheard, and says how it went once", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockRejectedValueOnce(dropped()).mockImplementationOnce(async () => ({
      type: "session_import_status",
      progress: ended({ submission_id: sent(request) }),
    }));
    // Sent to the background before the status answers.
    const started = startImport();
    detachImport();
    await started;
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Imported 4 conversations.", variant: "success" }),
    );
    expect(loadProjects).toHaveBeenCalledTimes(1);
    // A repeated end says nothing more.
    applyImportEvent(ended(), "local");
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledTimes(1);
  });

  it("never takes another device's run: its lost refusal says it couldn't confirm", async () => {
    // The phone imports on this computer; this start is refused ("already
    // running") and the refusal is lost.
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/other"] });
    request.mockRejectedValueOnce(dropped()).mockResolvedValueOnce({
      type: "session_import_status",
      progress: run({ import_id: "imp_phone", submission_id: "sub_phone" }),
    });
    await startImport();
    expect(getImportState().starting).toBe(false);
    expect(getImportState().progress).toBeNull();
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Couldn't confirm that the import started.",
        variant: "error",
      }),
    );
    // The phone's run ends: its projects are read, and it is not reported here.
    applyImportEvent(ended({ import_id: "imp_phone", submission_id: "sub_phone" }), "local");
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledWith("local", { force: true });
  });

  it("never guesses on a daemon that echoes no submission id", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    // An older daemon: the run may well be this start's, but nothing says so.
    request
      .mockRejectedValueOnce(dropped())
      .mockResolvedValueOnce({ type: "session_import_status", progress: run() });
    await startImport();
    expect(getImportState().progress).toBeNull();
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Couldn't confirm that the import started." }),
    );
    // Its end still reads the computer's projects, once, with no notice of
    // its own.
    applyImportEvent(ended(), "local");
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(loadProjects).toHaveBeenCalledTimes(1);
  });

  it("says it could not confirm the start when its computer runs nothing", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request
      .mockRejectedValueOnce(dropped())
      .mockResolvedValueOnce({ type: "session_import_status", progress: null });
    await startImport();
    expect(getImportState().starting).toBe(false);
    expect(getImportState().progress).toBeNull();
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Couldn't confirm that the import started.",
        variant: "error",
      }),
    );
  });

  it("never takes a run this view already follows: that start was refused", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockImplementationOnce(async () => ({
      type: "session_import_status",
      progress: run({ submission_id: sent(request) }),
    }));
    await startImport();
    const first = sent(request);
    detachImport();
    request.mockRejectedValueOnce(dropped()).mockResolvedValueOnce({
      type: "session_import_status",
      progress: run({ submission_id: first }),
    });
    await startImport();
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Couldn't confirm that the import started." }),
    );
    // The first run still ends once.
    applyImportEvent(ended(), "local");
    expect(pushToast).toHaveBeenCalledTimes(2);
  });

  it("shows a daemon's refusal at once and asks nothing more", async () => {
    resetImportStoreForTests({ machine: "local", scan: scan(), selected: ["path:/home/me/api"] });
    request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "conflict",
        message: "An import is already running.",
        hint: null,
      }),
    );
    await startImport();
    expect(request).toHaveBeenCalledTimes(1);
    expect(getImportState().starting).toBe(false);
    expect(pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Couldn't start the import.",
        description: "An import is already running.",
      }),
    );
    handshake("local");
    expect(request).toHaveBeenCalledTimes(1);
  });
});

it("forgets the scan of a computer that goes, and an answer that comes after", async () => {
  request.mockResolvedValue({ type: "session_imports", scan: scan() });
  await loadImportScan("local");
  expect(getImportState().scan).not.toBeNull();
  const late = later<unknown>();
  request.mockReturnValue(late.promise);
  const again = loadImportScan("local");
  tellThreadsForgotten((target) => target === "local");
  expect(getImportState()).toMatchObject({ machine: null, scan: null, selected: [] });
  late.resolve({ type: "session_imports", scan: scan() });
  await again;
  expect(getImportState().scan).toBeNull();
});
