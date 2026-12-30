import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectClone } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";

const appState = {
  localHostId: "host_box",
  ui: { addProjectOpen: false },
  focus: "local" as string | null,
  elsewhere: { studio: {} } as Record<string, unknown>,
};
const appListeners = vi.hoisted(() => new Set<() => void>());
const request = vi.fn();
/** A second computer's own connection, kept in the background. */
const studioRequest = vi.fn();
const front = { key: "local" };
const openNewThread = vi.hoisted(() => vi.fn());
/** Handshake listeners (`onMachineReady`); `handshake` plays one computer's. */
const ready = vi.hoisted(() => new Set<(key: string) => void>());
const handshake = (key: string) => {
  for (const listener of ready) listener(key);
};

/** Submission ids handed out so far; the mock numbers them `sub_1`, `sub_2`, ... */
const submissions = vi.hoisted(() => ({ count: 0 }));

vi.mock("@/lib/store/appStore", () => ({
  store: {
    subscribe: (listener: () => void) => {
      appListeners.add(listener);
      return () => appListeners.delete(listener);
    },
  },
  connectedMachines: (state: typeof appState) => [
    ...(state.focus ? [state.focus] : []),
    ...Object.keys(state.elsewhere),
  ],
  getState: () => appState,
  machineRef: (key?: string | null) => {
    const machine = key ?? front.key;
    return { machine, client: { request: machine === "studio" ? studioRequest : request } };
  },
  frontMachine: () => front.key,
  onMachineReady: (listener: (key: string) => void) => {
    ready.add(listener);
    return () => ready.delete(listener);
  },
  sliceFor: (key: string) => (key === "studio" ? { localHostId: "host_studio" } : appState),
  openNewThread,
  newStartId: () => `sub_${++submissions.count}`,
}));

const toasts = vi.hoisted(() => ({
  pushToast: vi.fn(),
  progressToast: vi.fn(),
  dismissToast: vi.fn(),
}));
vi.mock("@/lib/toast", () => toasts);

const projects = vi.hoisted(() => ({ rememberProject: vi.fn() }));
vi.mock("./store", () => ({
  rememberProject: projects.rememberProject,
  getProjectsState: () => ({
    home: "/home/me",
    byMachine: { local: { home: "/home/me" }, studio: { home: "/Users/me" } },
  }),
  shortPath: (path: string, home?: string | null) =>
    home && path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path,
}));

import { emitProjectCloneFrame, setFrameFront, setFrameMachine } from "@/lib/client/frames";
import { beginAddThenThread, clearPendingAdd, pendingAdd } from "../newThread/continueAfterAdd";
import {
  applyClone,
  cancelClone,
  cloneDialogShown,
  cloneProgressText,
  detachClone,
  forgetClone,
  formatBytes,
  getCloneState,
  loadClones,
  resetCloneStoreForTests,
  saveManagedRoot,
  startClone,
} from "./cloneStore";

await ensureNamespaces(["dialogs"]);

function clone(patch: Partial<ProjectClone> = {}): ProjectClone {
  return {
    clone_id: "cln_1",
    host: "host_box",
    url: "https://github.com/acme/api.git",
    path: "/home/me/rein/api",
    state: "running",
    stage: "connecting",
    stage_percent: null,
    percent: null,
    received_bytes: null,
    bytes_per_second: null,
    stalled: false,
    error: null,
    project: null,
    reused: false,
    started_at: "2026-12-01T00:00:00Z",
    finished_at: null,
    ...patch,
  };
}

const project = {
  id: "prj_1",
  host: "host_box",
  path: "/home/me/rein/api",
  name: "api",
  created_at: "2026-12-01T00:00:00Z",
  git: true,
};

beforeEach(() => {
  vi.clearAllMocks();
  front.key = "local";
  setFrameMachine(null);
  setFrameFront(null);
  appState.ui.addProjectOpen = false;
  appState.focus = "local";
  appState.elsewhere = { studio: {} };
  resetCloneStoreForTests();
  clearPendingAdd();
});

describe("clone progress words", () => {
  it("formats sizes in binary units without trailing zeros", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(26_214_400)).toBe("25 MB");
    expect(formatBytes(1_288_490_189)).toBe("1.2 GB");
    expect(formatBytes(157_286_400)).toBe("150 MB");
  });

  it("names the stage, then the amounts", () => {
    expect(cloneProgressText(clone())).toBe("Connecting");
    expect(
      cloneProgressText(
        clone({
          stage: "receiving",
          stage_percent: 12,
          percent: 9,
          received_bytes: 157_286_400,
          bytes_per_second: 26_214_400,
        }),
      ),
    ).toBe("Receiving objects · 150 MB received · 25 MB/s");
    expect(cloneProgressText(clone({ stage: "counting", stage_percent: 38 }))).toBe(
      "Counting objects · 38%",
    );
    // A quiet server before the download reads as waiting, not stalled.
    expect(cloneProgressText(clone({ stage: "counting", stalled: true }))).toBe(
      "Waiting for the server",
    );
    // A stalled download drops its last speed, which is no longer true.
    expect(
      cloneProgressText(
        clone({
          stage: "receiving",
          stage_percent: 40,
          received_bytes: 157_286_400,
          bytes_per_second: 26_214_400,
          stalled: true,
        }),
      ),
    ).toBe("Receiving objects · 150 MB received · No data for a while");
  });
});

describe("a clone's computer (ADR-134)", () => {
  const studioProject = { ...project, host: "host_studio", path: "/Users/me/rein/api" };

  it("keeps a clone on the computer it was started on, whatever is in front when it answers", async () => {
    // Add project on the Studio, then the Mac comes to the front before the
    // daemon answers that it reused a checkout already there.
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    let answer: (value: unknown) => void = () => undefined;
    studioRequest.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    const started = startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    front.key = "local";
    answer({
      type: "project_clone",
      clone: clone({
        host: "host_studio",
        state: "done",
        percent: 100,
        reused: true,
        project: studioProject,
      }),
    });
    await started;
    expect(studioRequest).toHaveBeenCalledWith(
      expect.objectContaining({ type: "start_project_clone", host: "host_studio" }),
    );
    expect(request).not.toHaveBeenCalled();
    // The Studio's list, never the Mac's.
    expect(projects.rememberProject).toHaveBeenCalledWith(studioProject, "studio");
    // The dialog shows the Mac now: no draft opens under it; the toast offers
    // the thread on the Studio.
    expect(getCloneState().watching).toBeNull();
    expect(pendingAdd()?.added).toBeNull();
    const [input] = toasts.pushToast.mock.calls.at(-1) ?? [];
    expect(input.description).toBe(
      "~/rein/api already held this repository, so it was added as it is.",
    );
    input.action.onClick();
    expect(openNewThread).toHaveBeenCalledWith({
      host: "host_studio",
      workspace: studioProject.path,
      machine: "studio",
    });
  });

  function later<T>() {
    let resolve: (value: T) => void = () => undefined;
    const promise = new Promise<T>((done) => {
      resolve = done;
    });
    return { promise, resolve };
  }

  it("offers Start a thread on the clone's computer when its ending frame beats the start's reply", async () => {
    // Add project… from the thread chooser on the Studio; the Mac comes to
    // the front; the daemon reuses a checkout and its ending frame arrives
    // before the start's reply names the clone.
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    front.key = "studio";
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    const reply = later<unknown>();
    studioRequest.mockReturnValueOnce(reply.promise);
    const started = startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    front.key = "local";
    setFrameFront((source) => source !== studioClient);
    const ended = clone({
      host: "host_studio",
      state: "done",
      percent: 100,
      reused: true,
      project: studioProject,
    });
    emitProjectCloneFrame(studioClient, { clone: ended });
    // Nothing is said until the reply tells whose clone this is.
    expect(toasts.pushToast).not.toHaveBeenCalled();
    expect(projects.rememberProject).toHaveBeenCalledWith(studioProject, "studio");
    reply.resolve({ type: "project_clone", clone: ended });
    await started;
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    const [input] = toasts.pushToast.mock.calls[0] ?? [];
    expect(input.action.label).toBe("Start a thread");
    input.action.onClick();
    expect(openNewThread).toHaveBeenCalledWith({
      host: "host_studio",
      workspace: studioProject.path,
      machine: "studio",
    });
  });

  it("offers Start a thread when the reply comes first, even if the add was given up before it", async () => {
    // The intent is the submit's: "Continue in background" (which gives up
    // the pending add) before the reply still gets the offer in the toast.
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    front.key = "studio";
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    const reply = later<unknown>();
    studioRequest.mockReturnValueOnce(reply.promise);
    const started = startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    front.key = "local";
    appState.ui.addProjectOpen = false;
    clearPendingAdd();
    reply.resolve({ type: "project_clone", clone: clone({ host: "host_studio" }) });
    await started;
    emitProjectCloneFrame(studioClient, {
      clone: clone({ host: "host_studio", state: "done", percent: 100, project: studioProject }),
    });
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    const [input] = toasts.pushToast.mock.calls[0] ?? [];
    expect(input.action.label).toBe("Start a thread");
    input.action.onClick();
    expect(openNewThread).toHaveBeenCalledWith({
      host: "host_studio",
      workspace: studioProject.path,
      machine: "studio",
    });
  });

  it("lists a clone this view did not start on its computer, and says nothing of it", () => {
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    setFrameFront((source) => source !== studioClient);
    emitProjectCloneFrame(studioClient, {
      clone: clone({ clone_id: "cln_other", host: "host_studio" }),
    });
    emitProjectCloneFrame(studioClient, {
      clone: clone({
        clone_id: "cln_other",
        host: "host_studio",
        state: "done",
        percent: 100,
        project: studioProject,
      }),
    });
    expect(projects.rememberProject).toHaveBeenCalledWith(studioProject, "studio");
    expect(toasts.progressToast).not.toHaveBeenCalled();
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("hears a clone end on a computer in the background, and updates that computer", async () => {
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio" }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    // The Mac is in front: only its frames pass the front-only filter, so
    // the Studio's must come through the clone channel's every-computer rule.
    setFrameFront((source) => source !== studioClient);
    toasts.progressToast.mockClear();
    emitProjectCloneFrame(studioClient, {
      clone: clone({ host: "host_studio", stage: "receiving" }),
    });
    expect(toasts.progressToast).toHaveBeenCalled();
    emitProjectCloneFrame(studioClient, {
      clone: clone({ host: "host_studio", state: "done", percent: 100, project: studioProject }),
    });
    expect(projects.rememberProject).toHaveBeenCalledWith(studioProject, "studio");
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Added api.", variant: "success" }),
    );
  });

  it("cancels a clone on its own computer", async () => {
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio" }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio", state: "cancelled" }),
    });
    await cancelClone("cln_1");
    expect(studioRequest).toHaveBeenCalledWith({
      type: "cancel_project_clone",
      host: "host_studio",
      clone_id: "cln_1",
    });
    expect(request).not.toHaveBeenCalled();
  });

  it("never shows a clone in a dialog opened after the one it was started from (ADR-134)", async () => {
    // A clone from the thread chooser on the Mac; the dialog closes (sent to
    // the background) and a new one opens: it starts empty, and the clone's
    // end is a toast that still offers the thread.
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    expect(getCloneState().watching).toBe("cln_1");
    clearPendingAdd();
    cloneDialogShown(false);
    cloneDialogShown(true);
    expect(getCloneState().watching).toBeNull();
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(pendingAdd()).toBeNull();
    const [input] = toasts.pushToast.mock.calls.at(-1) ?? [];
    expect(input.title).toBe("Added api.");
    expect(input.action.label).toBe("Start a thread");
  });

  it("shows a clone whose reply comes after its dialog closed in no dialog (ADR-134)", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    const reply = later<unknown>();
    request.mockReturnValueOnce(reply.promise);
    const started = startClone({ url: "acme/api", parent: null, folder: null });
    cloneDialogShown(false);
    cloneDialogShown(true);
    reply.resolve({ type: "project_clone", clone: clone() });
    await started;
    expect(getCloneState().watching).toBeNull();
    expect(toasts.progressToast).toHaveBeenCalled();
  });

  it("lets a clone go with its computer, out of the dialog and its toast (ADR-134)", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    front.key = "studio";
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio" }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    expect(getCloneState().watching).toBe("cln_1");
    // The Studio is removed while it clones.
    appState.elsewhere = {};
    for (const listener of appListeners) listener();
    expect(getCloneState().watching).toBeNull();
    expect(getCloneState().clones).toEqual({});
    expect(toasts.dismissToast).toHaveBeenCalledWith("clone\u0000cln_1");
    // A later dialog has nothing of it either.
    cloneDialogShown(false);
    expect(toasts.progressToast).not.toHaveBeenCalled();
  });

  it("detaches a shown clone when the dialog moves to another computer, and still ends it in one toast (ADR-134)", async () => {
    // A clone on the Mac shown in the dialog; the Mac drops and the dialog
    // moves to the Studio.
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null }, "local");
    expect(getCloneState().watching).toBe("cln_1");
    expect(toasts.progressToast).not.toHaveBeenCalled();
    front.key = "studio";
    appState.focus = "studio";
    appState.elsewhere = { local: {} };
    for (const listener of appListeners) listener();
    // The dialog detaches on the computer change (AddProjectDialog test).
    detachClone();
    // The Studio's form shows; the clone goes on in a toast.
    expect(getCloneState().watching).toBeNull();
    expect(toasts.progressToast).toHaveBeenCalledWith(
      "clone\u0000cln_1",
      expect.objectContaining({ title: expect.stringContaining("api") }),
    );
    // The Mac comes back and the clone ends: one toast, also for a repeated end.
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Added api.", variant: "success" }),
    );
    expect(toasts.dismissToast).toHaveBeenCalledWith("clone\u0000cln_1");
  });

  it("never shows a clone whose start was sent before the dialog moved away and back (ADR-134 rule 4)", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    const reply = later<unknown>();
    request.mockReturnValueOnce(reply.promise);
    const started = startClone({ url: "acme/api", parent: null, folder: null }, "local");
    // The dialog moves to the Studio and back to the Mac before the reply.
    detachClone();
    reply.resolve({ type: "project_clone", clone: clone() });
    await started;
    expect(getCloneState().watching).toBeNull();
    expect(toasts.progressToast).toHaveBeenCalledWith(
      "clone\u0000cln_1",
      expect.objectContaining({ title: expect.stringContaining("api") }),
    );
    applyClone(clone({ state: "failed", error: null }), "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Could not clone api", variant: "error" }),
    );
  });

  it("ends a clone whose ending frame was missed once its computer reconnects, once", async () => {
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio" }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    // The Studio's connection dropped while the clone ended; it comes back
    // with the Mac still in front.
    studioRequest.mockResolvedValueOnce({
      type: "project_clones",
      clones: [clone({ host: "host_studio", state: "done", percent: 100, project: studioProject })],
    });
    handshake("studio");
    await vi.waitFor(() => expect(toasts.pushToast).toHaveBeenCalledTimes(1));
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Added api.", variant: "success" }),
    );
    expect(toasts.dismissToast).toHaveBeenCalledWith("clone\u0000cln_1");
    expect(projects.rememberProject).toHaveBeenCalledWith(studioProject, "studio");
    // Nothing is followed there any more: the next handshake asks nothing.
    studioRequest.mockClear();
    handshake("studio");
    expect(studioRequest).not.toHaveBeenCalled();
  });

  it("drops a clone its computer's restarted daemon no longer lists, out of the dialog", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    front.key = "studio";
    studioRequest.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ host: "host_studio" }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    expect(getCloneState().watching).toBe("cln_1");
    studioRequest.mockResolvedValueOnce({ type: "project_clones", clones: [] });
    handshake("studio");
    await vi.waitFor(() => expect(getCloneState().watching).toBeNull());
    expect(getCloneState().clones).toEqual({});
    expect(toasts.dismissToast).toHaveBeenCalledWith("clone\u0000cln_1");
    // A late frame of the lost clone says nothing.
    applyClone(clone({ host: "host_studio", state: "done", project: studioProject }), "studio");
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("drops a frame from a computer that is no longer connected", () => {
    setFrameMachine(() => null);
    emitProjectCloneFrame({}, { clone: clone({ state: "done", project }) });
    expect(projects.rememberProject).not.toHaveBeenCalled();
    expect(getCloneState().clones).toEqual({});
  });
});

describe("background clones", () => {
  it("starts a clone into the managed folder and watches it", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    const result = await startClone({ url: " acme/api ", parent: null, folder: "  " });
    expect(request).toHaveBeenCalledWith({
      type: "start_project_clone",
      host: "host_box",
      url: "acme/api",
      parent: null,
      folder: null,
      name: null,
      submission_id: expect.stringMatching(/^sub_/),
    });
    expect(result).toEqual({ clone: clone() });
    expect(getCloneState().watching).toBe("cln_1");
  });

  it("words a refused start", async () => {
    request.mockRejectedValueOnce(
      new ReinRequestError({
        code: "invalid_request",
        message: "“x” is not a repository URL",
        hint: "Paste an HTTPS or SSH clone URL, or type owner/repo for GitHub.",
      }),
    );
    const result = await startClone({ url: "x", parent: null, folder: null });
    expect("error" in result && result.error).toContain("not a repository URL");
  });

  it("shows a running clone in a toast with Cancel while the dialog is closed", async () => {
    request.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ stage: "receiving", stage_percent: 5, percent: 4 }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null });
    expect(toasts.progressToast).toHaveBeenCalledTimes(1);
    const [, input] = toasts.progressToast.mock.calls[0] ?? [];
    expect(input.title).toBe("Cloning api");
    // The toast has no bar, so it carries the whole clone's percent.
    expect(input.description).toBe("Receiving objects · 4%");
    request.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ state: "cancelled" }),
    });
    input.action.onClick();
    await vi.waitFor(() => expect(getCloneState().clones.cln_1?.state).toBe("cancelled"));
    expect(request).toHaveBeenCalledWith({
      type: "cancel_project_clone",
      host: "host_box",
      clone_id: "cln_1",
    });
    expect(toasts.dismissToast).toHaveBeenCalled();
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("keeps the toast away while the dialog shows the clone", async () => {
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ stage: "receiving", stage_percent: 5 }), "local");
    expect(toasts.progressToast).not.toHaveBeenCalled();
    // Closing the dialog hands the clone to a toast.
    appState.ui.addProjectOpen = false;
    cloneDialogShown(false);
    expect(getCloneState().watching).toBeNull();
    expect(toasts.progressToast).toHaveBeenCalledTimes(1);
  });

  it("registers the project and says where it went once", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(projects.rememberProject).toHaveBeenCalledWith(project, "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Added api.",
        description: "~/rein/api is in the sidebar, ready for its first thread.",
        variant: "success",
      }),
    );
  });

  it("offers Start a thread when a clone for a new thread finishes in the background", async () => {
    // "Add project…" from the new-thread chooser, then the clone is sent to
    // the background: the draft must not open by itself minutes later.
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    appState.ui.addProjectOpen = false;
    cloneDialogShown(false);
    clearPendingAdd();
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    const [input] = toasts.pushToast.mock.calls.at(-1) ?? [];
    expect(input.action.label).toBe("Start a thread");
    expect(openNewThread).not.toHaveBeenCalled();
    input.action.onClick();
    expect(openNewThread).toHaveBeenCalledWith({
      host: "host_box",
      workspace: project.path,
      machine: "local",
    });
  });

  it("offers nothing extra when the dialog still shows the finished clone", async () => {
    // The chooser continues into the draft itself; the toast only says where it went.
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(toasts.pushToast.mock.calls.at(-1)?.[0].action).toBeUndefined();
  });

  it("continues into the most recent project when the clone only reopened it", async () => {
    // The project is already listed last, so the list itself does not change
    // in a way that names it; the finished clone does.
    beginAddThenThread(() => true);
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ state: "done", percent: 100, project, reused: true }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null });
    expect(pendingAdd()?.added).toEqual(project);
  });

  it("offers nothing extra for an ordinary clone", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(toasts.pushToast.mock.calls.at(-1)?.[0].action).toBeUndefined();
  });

  it("says when the folder already held the repository", async () => {
    request.mockResolvedValueOnce({
      type: "project_clone",
      clone: clone({ state: "done", reused: true, project }),
    });
    await startClone({ url: "acme/api", parent: null, folder: null });
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        description: "~/rein/api already held this repository, so it was added as it is.",
      }),
    );
  });

  it("raises a failure as a toast only when the dialog is not showing it", async () => {
    const error = { code: "invalid_request" as const, message: "repository not found", hint: null };
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "failed", error }), "local");
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Could not clone api", variant: "error" }),
    );

    vi.clearAllMocks();
    appState.ui.addProjectOpen = true;
    cloneDialogShown(true);
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone({ clone_id: "cln_2" }) });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ clone_id: "cln_2", state: "failed", error }), "local");
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("names the unfinished checkout once when cancelling leaves files", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    const stopped = clone({
      state: "cancelled",
      path: "/work/api",
      error: { code: "conflict", message: "unfinished", hint: null },
    });
    applyClone(stopped, "local");
    applyClone(stopped, "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ description: expect.stringContaining("/work/api") }),
    );
  });

  it("never steps back from an ending to a late progress frame", () => {
    applyClone(clone({ state: "cancelled" }), "local");
    applyClone(clone({ stage: "receiving", stage_percent: 50 }), "local");
    expect(getCloneState().clones.cln_1?.state).toBe("cancelled");
  });

  it("announces a clone's end once when a later list still shows it running", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    // A list read before the end answers after it, still saying running; the
    // dialog had already forgotten the ended clone.
    forgetClone("cln_1");
    toasts.progressToast.mockClear();
    request.mockResolvedValueOnce({ type: "project_clones", clones: [clone()] });
    await loadClones();
    expect(toasts.progressToast).not.toHaveBeenCalled();
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
  });

  /*
   * GPT round 11: a clone list keeps ended clones for a while. Clone A ends
   * here and is removed; a later list read (a lost start's recovery, a
   * reconnect) still shows A done and must not put its project back.
   */
  it("never puts back a removed project from an old ending in a clone list", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }), "local");
    expect(projects.rememberProject).toHaveBeenCalledTimes(1);
    // The person removes the project; a later list still lists A as done.
    projects.rememberProject.mockClear();
    request.mockResolvedValueOnce({
      type: "project_clones",
      clones: [clone({ state: "done", percent: 100, project })],
    });
    await loadClones();
    expect(projects.rememberProject).not.toHaveBeenCalled();
    // A live end frame of another device's clone still adds its project.
    applyClone(clone({ clone_id: "cln_7", state: "done", percent: 100, project }), "local");
    expect(projects.rememberProject).toHaveBeenCalledTimes(1);
  });

  it("does not announce clones that ended before this view connected", async () => {
    request.mockResolvedValueOnce({
      type: "project_clones",
      clones: [clone({ state: "done", project }), clone({ clone_id: "cln_2" })],
    });
    await loadClones();
    expect(toasts.pushToast).not.toHaveBeenCalled();
    expect(Object.keys(getCloneState().clones)).toEqual(["cln_1", "cln_2"]);
    expect(toasts.progressToast).toHaveBeenCalledTimes(1);
  });

  it("reports a cancel that the daemon refused", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone({ clone_id: "cln_9" }) });
    await startClone({ url: "acme/api", parent: null, folder: null });
    request.mockRejectedValueOnce(
      new ReinRequestError({ code: "not_found", message: "no clone cln_9", hint: null }),
    );
    await cancelClone("cln_9");
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Could not cancel the clone", variant: "error" }),
    );
  });
});

describe("the managed folder", () => {
  it("saves a folder, and an empty one as the default", async () => {
    const settings = { managed_root: "/home/me/code", default_managed_root: "/home/me/rein" };
    request.mockResolvedValue({ type: "project_settings", settings });
    expect(await saveManagedRoot(" ~/code ")).toBe(true);
    expect(request).toHaveBeenLastCalledWith({
      type: "set_project_settings",
      host: "host_box",
      managed_root: "~/code",
    });
    expect(getCloneState().settings).toEqual(settings);
    await saveManagedRoot("  ");
    expect(request).toHaveBeenLastCalledWith({
      type: "set_project_settings",
      host: "host_box",
      managed_root: null,
    });
  });
});

describe("a clone start whose reply never came (ADR-134 rule 2)", () => {
  // The connection closed after the start was written; the daemon took it.
  const dropped = () => new ReinRequestError(clientProto("internal", "closed"));
  // While the Studio is away, its list can't be read.
  const away = () => new ReinRequestError(clientProto("internal", "notConnected"));
  const studioProject = { ...project, host: "host_studio", path: "/Users/me/rein/api" };
  const onStudio = (patch: Partial<ProjectClone> = {}) =>
    clone({ host: "host_studio", path: "/Users/me/rein/api", ...patch });
  /** The submission id the last clone start sent through `client`. */
  const sent = (client: ReturnType<typeof vi.fn>): string => {
    const starts = client.mock.calls
      .map(([body]) => body as { type: string; submission_id?: string })
      .filter((body) => body.type === "start_project_clone");
    const id = starts.at(-1)?.submission_id;
    if (!id) throw new Error("no clone start sent a submission id");
    return id;
  };

  it("sends a new submission id with every start", async () => {
    studioRequest
      .mockResolvedValueOnce({ type: "project_clone", clone: onStudio() })
      .mockResolvedValueOnce({ type: "project_clone", clone: onStudio({ clone_id: "cln_2" }) });
    await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    const first = sent(studioRequest);
    await startClone({ url: "acme/web", parent: null, folder: null }, "studio");
    expect(first).toMatch(/^sub_/);
    expect(sent(studioRequest)).not.toBe(first);
  });

  it("takes the clone that echoes its submission id on reconnecting, for the start's own thread, and ends it in one notice", async () => {
    beginAddThenThread(() => true);
    studioRequest.mockRejectedValueOnce(dropped()).mockRejectedValueOnce(away());
    let result: Awaited<ReturnType<typeof startClone>> | null = null;
    const started = startClone({ url: "team-b/api", parent: null, folder: null }, "studio").then(
      (value) => {
        result = value;
      },
    );
    await vi.waitFor(() => expect(studioRequest).toHaveBeenCalledTimes(2));
    // Nothing is said yet: the clone may be running there.
    expect(result).toBeNull();
    // The Studio comes back. Another device's clone of team-a/api, a
    // repository with the same name, runs there too, and stays that device's.
    const ours = onStudio({
      url: "https://github.com/team-b/api",
      submission_id: sent(studioRequest),
    });
    studioRequest.mockResolvedValueOnce({
      type: "project_clones",
      clones: [
        onStudio({
          clone_id: "cln_team_a",
          url: "https://github.com/team-a/api",
          path: "/Users/me/rein/api-team-a",
          submission_id: "sub_phone",
        }),
        ours,
      ],
    });
    handshake("studio");
    await started;
    expect(result).toEqual({ clone: ours });
    applyClone({ ...ours, state: "done", percent: 100, project: studioProject }, "studio");
    applyClone({ ...ours, state: "done", percent: 100, project: studioProject }, "studio");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Added api.",
        variant: "success",
        // Submitted for a new thread: the notice offers to start it.
        action: expect.objectContaining({ label: "Start a thread" }),
      }),
    );
    // Taken once: the next handshake follows nothing of this start.
    studioRequest.mockResolvedValueOnce({ type: "project_clones", clones: [] });
    handshake("studio");
    await vi.waitFor(() => expect(studioRequest).toHaveBeenCalledTimes(4));
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
  });

  it("never takes another device's clone of a repository with the same name", async () => {
    // team-a/api is cloning there for another device; the reply to this
    // start of team-b/api is lost, and the daemon never took it.
    beginAddThenThread(() => true);
    cloneDialogShown(true);
    studioRequest.mockRejectedValueOnce(dropped()).mockResolvedValueOnce({
      type: "project_clones",
      clones: [
        onStudio({
          clone_id: "cln_team_a",
          url: "https://github.com/team-a/api",
          submission_id: "sub_phone",
        }),
      ],
    });
    front.key = "studio";
    const result = await startClone({ url: "team-b/api", parent: null, folder: null }, "studio");
    expect("error" in result && result.error).toContain("Couldn't confirm that the clone started.");
    // Not shown in the dialog, and its end opens no draft and offers none.
    expect(getCloneState().watching).toBeNull();
    applyClone(
      onStudio({
        clone_id: "cln_team_a",
        url: "https://github.com/team-a/api",
        submission_id: "sub_phone",
        state: "done",
        percent: 100,
        project: studioProject,
      }),
      "studio",
    );
    expect(openNewThread).not.toHaveBeenCalled();
    expect(toasts.pushToast).not.toHaveBeenCalledWith(
      expect.objectContaining({ action: expect.objectContaining({ label: "Start a thread" }) }),
    );
  });

  it("never guesses on a daemon that echoes no submission id", async () => {
    // An older daemon lists the clone, maybe this start's, with no id.
    studioRequest.mockRejectedValueOnce(dropped()).mockResolvedValueOnce({
      type: "project_clones",
      clones: [onStudio()],
    });
    const result = await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    expect("error" in result && result.error).toContain("Couldn't confirm that the clone started.");
    expect(getCloneState().watching).toBeNull();
  });

  it("takes its clone that already ended, and says how it went once", async () => {
    // The folder already held the repository: the daemon answered with a
    // finished clone, and that answer was lost.
    studioRequest.mockRejectedValueOnce(dropped()).mockImplementationOnce(async () => ({
      type: "project_clones",
      clones: [
        onStudio({
          state: "done",
          percent: 100,
          reused: true,
          project: studioProject,
          submission_id: sent(studioRequest),
        }),
      ],
    }));
    const result = await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    expect("clone" in result && result.clone.state).toBe("done");
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Added api.", variant: "success" }),
    );
  });

  it("says it could not confirm the clone when its computer lists none of its own", async () => {
    studioRequest.mockRejectedValueOnce(dropped()).mockResolvedValueOnce({
      type: "project_clones",
      clones: [onStudio({ clone_id: "cln_other", url: "https://github.com/acme/web" })],
    });
    const result = await startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    expect("error" in result && result.error).toContain("Couldn't confirm that the clone started.");
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("still words a refusal at once, and asks for no list", async () => {
    studioRequest.mockRejectedValueOnce(
      new ReinRequestError({
        code: "invalid_request",
        message: "Not a repository URL",
        hint: null,
      }),
    );
    const result = await startClone({ url: "x", parent: null, folder: null }, "studio");
    expect("error" in result && result.error).toContain("Not a repository URL");
    expect(studioRequest).toHaveBeenCalledTimes(1);
  });
});
