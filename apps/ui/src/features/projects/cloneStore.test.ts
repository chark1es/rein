import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectClone } from "@/gen";
import { ReinRequestError } from "@/lib/client/errors";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";

const appState = { localHostId: "host_box", ui: { addProjectOpen: false } };
const request = vi.fn();
/** A second computer's own connection, kept in the background. */
const studioRequest = vi.fn();
const front = { key: "local" };
const openNewThread = vi.hoisted(() => vi.fn());

vi.mock("@/lib/store/appStore", () => ({
  getState: () => appState,
  machineRef: (key?: string | null) => {
    const machine = key ?? front.key;
    return { machine, client: { request: machine === "studio" ? studioRequest : request } };
  },
  frontMachine: () => front.key,
  sliceFor: (key: string) => (key === "studio" ? { localHostId: "host_studio" } : appState),
  openNewThread,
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
  formatBytes,
  getCloneState,
  loadClones,
  resetCloneStoreForTests,
  saveManagedRoot,
  startClone,
} from "./cloneStore";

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
    beginAddThenThread();
    appState.ui.addProjectOpen = true;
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
    beginAddThenThread();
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
    beginAddThenThread();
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

  it("says another clone's ending once a waiting start's reply shows it was not this one", async () => {
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    beginAddThenThread();
    const reply = later<unknown>();
    studioRequest.mockReturnValueOnce(reply.promise);
    const started = startClone({ url: "acme/api", parent: null, folder: null }, "studio");
    emitProjectCloneFrame(studioClient, {
      clone: clone({
        clone_id: "cln_other",
        host: "host_studio",
        state: "done",
        percent: 100,
        project: studioProject,
      }),
    });
    expect(toasts.pushToast).not.toHaveBeenCalled();
    reply.resolve({ type: "project_clone", clone: clone({ host: "host_studio" }) });
    await started;
    expect(toasts.pushToast).toHaveBeenCalledTimes(1);
    expect(toasts.pushToast.mock.calls[0]?.[0].action).toBeUndefined();
  });

  it("hears a clone end on a computer in the background, and updates that computer", () => {
    const studioClient = {};
    setFrameMachine((source) => (source === studioClient ? "studio" : "local"));
    // The Mac is in front: only its frames pass the front-only filter, so
    // the Studio's must come through the clone channel's every-computer rule.
    setFrameFront((source) => source !== studioClient);
    emitProjectCloneFrame(studioClient, { clone: clone({ host: "host_studio" }) });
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
    const studioClient = {};
    setFrameMachine(() => "studio");
    emitProjectCloneFrame(studioClient, { clone: clone({ host: "host_studio" }) });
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

  it("drops a frame from a computer that is no longer connected", () => {
    setFrameMachine(() => null);
    emitProjectCloneFrame({}, { clone: clone({ state: "done", project }) });
    expect(projects.rememberProject).not.toHaveBeenCalled();
    expect(getCloneState().clones).toEqual({});
  });
});

describe("background clones", () => {
  it("starts a clone into the managed folder and watches it", async () => {
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    const result = await startClone({ url: " acme/api ", parent: null, folder: "  " });
    expect(request).toHaveBeenCalledWith({
      type: "start_project_clone",
      host: "host_box",
      url: "acme/api",
      parent: null,
      folder: null,
      name: null,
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
    applyClone(clone({ stage: "receiving", stage_percent: 5, percent: 4 }));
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

  it("keeps the toast away while the dialog shows the clone", () => {
    appState.ui.addProjectOpen = true;
    resetCloneStoreForTests({ watching: "cln_1" });
    applyClone(clone({ stage: "receiving", stage_percent: 5 }));
    expect(toasts.progressToast).not.toHaveBeenCalled();
    // Closing the dialog hands the clone to a toast.
    appState.ui.addProjectOpen = false;
    cloneDialogShown(false);
    expect(toasts.progressToast).toHaveBeenCalledTimes(1);
  });

  it("registers the project and says where it went once", () => {
    applyClone(clone({ state: "done", percent: 100, project }));
    applyClone(clone({ state: "done", percent: 100, project }));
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
    beginAddThenThread();
    appState.ui.addProjectOpen = true;
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    appState.ui.addProjectOpen = false;
    clearPendingAdd();
    applyClone(clone({ state: "done", percent: 100, project }));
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
    beginAddThenThread();
    appState.ui.addProjectOpen = true;
    request.mockResolvedValueOnce({ type: "project_clone", clone: clone() });
    await startClone({ url: "acme/api", parent: null, folder: null });
    applyClone(clone({ state: "done", percent: 100, project }));
    expect(toasts.pushToast.mock.calls.at(-1)?.[0].action).toBeUndefined();
  });

  it("continues into the most recent project when the clone only reopened it", async () => {
    // The project is already listed last, so the list itself does not change
    // in a way that names it; the finished clone does.
    beginAddThenThread();
    appState.ui.addProjectOpen = true;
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
    applyClone(clone({ state: "done", percent: 100, project }));
    expect(toasts.pushToast.mock.calls.at(-1)?.[0].action).toBeUndefined();
  });

  it("says when the folder already held the repository", () => {
    applyClone(clone({ state: "done", reused: true, project }));
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({
        description: "~/rein/api already held this repository, so it was added as it is.",
      }),
    );
  });

  it("raises a failure as a toast only when the dialog is not showing it", () => {
    const error = { code: "invalid_request" as const, message: "repository not found", hint: null };
    applyClone(clone({ state: "failed", error }));
    expect(toasts.pushToast).toHaveBeenCalledWith(
      expect.objectContaining({ title: "Could not clone api", variant: "error" }),
    );

    vi.clearAllMocks();
    resetCloneStoreForTests({ watching: "cln_2" });
    appState.ui.addProjectOpen = true;
    applyClone(clone({ clone_id: "cln_2", state: "failed", error }));
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("never steps back from an ending to a late progress frame", () => {
    applyClone(clone({ state: "cancelled" }));
    applyClone(clone({ stage: "receiving", stage_percent: 50 }));
    expect(getCloneState().clones.cln_1?.state).toBe("cancelled");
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
