// @vitest-environment jsdom

import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProjectClone } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
// Starts i18n with the English catalogue, as main.tsx does in the app.
import "@/lib/i18n";

const appState: {
  ui: { addProjectOpen: boolean };
  focus: string | null;
  elsewhere: Record<string, unknown>;
  machines: Record<string, { name: string }>;
  localHostId: string;
  hosts: Record<string, { name: string; platform?: string }>;
  connection: { status: string };
} = {
  ui: { addProjectOpen: true },
  // One computer: the dialog names its host and offers no computer choice.
  focus: null,
  elsewhere: {},
  machines: {},
  localHostId: "host_box",
  hosts: { host_box: { name: "box" } },
  connection: { status: "online" },
};

/** A run the dialog started, still going. */
const RUN = {
  import_id: "imp_1",
  running: true,
  projects_done: 0,
  projects_total: 1,
  conversations_done: 3,
  conversations_total: 9,
  imported: 3,
  skipped: 0,
  failed: 0,
  current_project: "api",
  warnings: [],
  finished_at: null,
};

// Every opening starts with no run of its own (ADR-134).
const importState: {
  machine: string | null;
  selected: string[];
  starting: boolean;
  progress: unknown;
} = {
  machine: "local",
  selected: ["path:/code/api"],
  starting: false,
  progress: null,
};

const cloneState: {
  clones: Record<string, ProjectClone>;
  watching: string | null;
  settings: { managed_root: string; default_managed_root: string } | null;
} = {
  clones: {},
  watching: null,
  settings: { managed_root: "/home/me/rein", default_managed_root: "/home/me/rein" },
};

const clones = vi.hoisted(() => ({
  startClone: vi.fn(async () => ({ error: "nope" })),
  cancelClone: vi.fn(async () => undefined),
  forgetClone: vi.fn(),
  // The store lets go of the shown clone (cloneStore test).
  detachClone: vi.fn(() => {
    cloneState.watching = null;
  }),
}));

function running(patch: Partial<ProjectClone> = {}): ProjectClone {
  return {
    clone_id: "cln_1",
    host: "host_box",
    url: "https://github.com/torvalds/linux.git",
    path: "/home/me/rein/linux",
    state: "running",
    stage: "receiving",
    stage_percent: 45,
    percent: 36,
    received_bytes: 1_288_490_189,
    bytes_per_second: 26_214_400,
    stalled: false,
    error: null,
    project: null,
    reused: false,
    started_at: "2026-12-01T00:00:00Z",
    finished_at: null,
    ...patch,
  };
}

vi.mock("./cloneStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./cloneStore")>();
  return {
    ...actual,
    useClones: (selector: (state: typeof cloneState) => unknown) => selector(cloneState),
    getCloneState: () => cloneState,
    startClone: clones.startClone,
    cancelClone: clones.cancelClone,
    forgetClone: clones.forgetClone,
    detachClone: clones.detachClone,
    cloneDialogShown: vi.fn(),
    loadClones: vi.fn(async () => undefined),
    loadProjectSettings: vi.fn(async () => undefined),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  useApp: (selector: (state: typeof appState) => unknown) => selector(appState),
  closeAddProject: vi.fn(),
  pushToast: vi.fn(),
  getState: () => appState,
  getClient: vi.fn(),
  connectedMachines: (state: typeof appState) => [
    ...(state.focus ? [state.focus] : []),
    ...Object.keys(state.elsewhere),
  ],
  sliceFor: () => ({ connection: { status: "online" } }),
  moveFrontNow: vi.fn(),
}));

const projectsStore = vi.hoisted(() => ({
  addProject: vi.fn(async (_source: unknown) => ({ error: "nope" }) as unknown),
  browseDirectories: vi.fn(
    async (_path: string | null, _machine?: string): Promise<unknown> => ({
      listing: {
        path: "/code",
        parent: null,
        home: "/home/me",
        entries: [],
        git: false,
      },
    }),
  ),
}));

vi.mock("./store", async (importOriginal) => ({
  shortPath: (await importOriginal<typeof import("./store")>()).shortPath,
  useProjects: (selector: (state: { home: string | null }) => unknown) =>
    selector({ home: "/home/me" }),
  getProjectsState: () => ({ home: "/home/me" }),
  rememberProject: vi.fn(),
  addProject: projectsStore.addProject,
  browseDirectories: projectsStore.browseDirectories,
}));

const imports = vi.hoisted(() => ({
  startImport: vi.fn(async () => {}),
  // The store lets go of the dialog's run (importStore test).
  detachImport: vi.fn(() => {
    Object.assign(importState, { progress: null, starting: false });
  }),
}));

vi.mock("./importStore", () => ({
  useImportState: (selector: (state: typeof importState) => unknown) => selector(importState),
  detachImport: imports.detachImport,
  startImport: imports.startImport,
}));

vi.mock("./ImportPanel", () => ({
  ImportPanel: ({ machine }: { machine: string }) => (
    <div data-testid="import-panel" data-machine={machine} />
  ),
}));

import {
  beginAddThenThread,
  clearPendingAdd,
  pendingAdd,
} from "@/features/newThread/continueAfterAdd";
import { AddProjectDialog, joinPath, useFolderBrowser } from "./AddProjectDialog";

await ensureNamespaces(["dialogs"]);

afterEach(() => {
  cleanup();
  clearPendingAdd();
});

beforeEach(() => {
  cloneState.clones = {};
  cloneState.watching = null;
  vi.clearAllMocks();
});

describe("AddProjectDialog", () => {
  it("shows only the import while its run is going, with no spinner", () => {
    const before = { ...importState };
    Object.assign(importState, { starting: true, progress: RUN });
    try {
      render(<AddProjectDialog />);
      // The run's own view; no other way to add is offered (ADR-134 rule 4).
      expect(screen.getByTestId("import-panel")).toBeDefined();
      expect(screen.queryByRole("radio")).toBeNull();
      expect(screen.getByRole("button", { name: "Importing…" })).toBeDefined();
      expect(screen.getByRole("button", { name: "Continue in background" })).toBeDefined();
      expect(document.querySelector(".animate-spin")).toBeNull();
    } finally {
      Object.assign(importState, before);
    }
  });

  it("imports on the dialog's computer and counts no other computer's selection (ADR-134)", async () => {
    const before = { ...importState };
    const beforeApp = { ...appState };
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
    });
    Object.assign(importState, { machine: "mac", starting: false, progress: null });
    try {
      const view = render(<AddProjectDialog />);
      fireEvent.click(screen.getByRole("radio", { name: /Import/ }));
      expect(screen.getByTestId("import-panel").dataset.machine).toBe("mac");
      fireEvent.click(screen.getByRole("button", { name: "Import 1 project" }));
      await waitFor(() => expect(imports.startImport).toHaveBeenCalledTimes(1));

      // The dialog moves to the Studio: its pane reads the Studio, and the
      // Mac's checked project is not the Studio's to import.
      imports.startImport.mockClear();
      appState.focus = "studio";
      view.rerender(<AddProjectDialog />);
      expect(screen.getByTestId("import-panel").dataset.machine).toBe("studio");
      const button = screen.getByRole("button", { name: "Import" }) as HTMLButtonElement;
      expect(button.disabled).toBe(true);
      fireEvent.click(button);
      expect(imports.startImport).not.toHaveBeenCalled();
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });
});

describe("the dialog's computer while work is in flight (ADR-134)", () => {
  const two = () => {
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
    });
  };
  const picker = () =>
    document.querySelector<HTMLButtonElement>('[data-picker="computer"]') as HTMLButtonElement;

  it("offers no computer and no other way to add while an import started here runs", () => {
    const before = { ...importState };
    const beforeApp = { ...appState };
    two();
    Object.assign(importState, { machine: "mac", starting: false, progress: RUN });
    try {
      render(<AddProjectDialog />);
      expect(picker()).toBeNull();
      expect(screen.queryByRole("radio")).toBeNull();
      expect(screen.getByTestId("import-panel").dataset.machine).toBe("mac");
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });

  it("offers no Import while a clone's start has not answered, and shows its failure in the dialog", async () => {
    const before = { ...importState };
    const beforeApp = { ...appState };
    two();
    Object.assign(importState, { machine: "mac", starting: false, progress: null });
    let answer: (value: { error: string }) => void = () => undefined;
    clones.startClone.mockReturnValueOnce(
      new Promise((resolve) => {
        answer = resolve;
      }),
    );
    try {
      render(<AddProjectDialog />);
      expect(picker()).not.toBeNull();
      fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
      fireEvent.change(screen.getByRole("textbox", { name: "Repository" }), {
        target: { value: "acme/api" },
      });
      fireEvent.click(screen.getByRole("button", { name: "Clone" }));
      await waitFor(() => expect(clones.startClone).toHaveBeenCalledTimes(1));
      // Before the reply: only the clone, no Import to cover it and no
      // computer to move to.
      expect(screen.queryByRole("radio", { name: /Import/ })).toBeNull();
      expect(picker()).toBeNull();
      expect(screen.queryByTestId("import-panel")).toBeNull();
      await act(async () => answer({ error: "repository not found" }));
      expect(screen.getByRole("alert").textContent).toContain("repository not found");
      expect(screen.getByRole("radio", { name: /Import/ })).toBeDefined();
      expect(picker().disabled).toBe(false);
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });
});

describe("work on a computer that went away (ADR-134)", () => {
  it("shows an import as interrupted and frees the computer choice while its computer is away", () => {
    const before = { ...importState };
    const beforeApp = { ...appState, connection: { ...appState.connection } };
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
      connection: { status: "reconnecting" },
    });
    Object.assign(importState, { machine: "mac", starting: false, progress: RUN });
    try {
      render(<AddProjectDialog />);
      const picker = document.querySelector<HTMLButtonElement>('[data-picker="computer"]');
      expect(picker?.disabled).toBe(false);
      expect(
        screen.getByText(
          "Mac is not connected. What was started there goes on, and a notice says how it ended once it is back.",
        ),
      ).toBeDefined();
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });

  it("detaches an import when the dialog moves to another computer, and is free back on its own", async () => {
    // Import on the Mac; the Mac drops; the Studio is chosen; the Mac comes
    // back and is chosen again before the import ends.
    const before = { ...importState };
    const beforeApp = { ...appState, connection: { ...appState.connection } };
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
      connection: { status: "reconnecting" },
    });
    Object.assign(importState, { machine: "mac", starting: false, progress: RUN });
    const { moveFrontNow } = await import("@/lib/store/appStore");
    const picker = () =>
      document.querySelector<HTMLButtonElement>('[data-picker="computer"]') as HTMLButtonElement;
    try {
      const view = render(<AddProjectDialog />);
      expect(screen.getByTestId("import-panel").dataset.machine).toBe("mac");
      expect(screen.queryByRole("radio")).toBeNull();
      fireEvent.pointerDown(picker(), { button: 0, pointerType: "mouse" });
      fireEvent.click(await screen.findByRole("menuitemradio", { name: /Studio/ }));
      expect(moveFrontNow).toHaveBeenCalledWith("studio", { park: true });
      Object.assign(appState, {
        focus: "studio",
        elsewhere: { mac: {} },
        connection: { status: "online" },
      });
      view.rerender(<AddProjectDialog />);
      expect(imports.detachImport).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("radio", { name: /Open folder/ })).toBeDefined();

      // Back on the Mac while its import still runs there: the Mac's
      // ordinary form, with the computer choice free.
      Object.assign(appState, { focus: "mac", elsewhere: { studio: {} } });
      Object.assign(importState, { machine: "mac" });
      view.rerender(<AddProjectDialog />);
      expect(screen.getByRole("radio", { name: /Open folder/ })).toBeDefined();
      expect(picker().disabled).toBe(false);
      expect(screen.queryByRole("button", { name: "Importing…" })).toBeNull();
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });

  it("offers another computer while a shown clone's computer is away, and goes on there", async () => {
    const before = { ...importState };
    const beforeApp = { ...appState, connection: { ...appState.connection } };
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
      connection: { status: "reconnecting" },
    });
    Object.assign(importState, { machine: "mac", starting: false, progress: null });
    cloneState.clones = { cln_1: running() };
    cloneState.watching = "cln_1";
    const { moveFrontNow } = await import("@/lib/store/appStore");
    try {
      const view = render(<AddProjectDialog />);
      expect(screen.getByRole("progressbar")).toBeDefined();
      const picker = document.querySelector<HTMLButtonElement>('[data-picker="computer"]');
      expect(picker?.disabled).toBe(false);
      fireEvent.pointerDown(picker as HTMLButtonElement, { button: 0, pointerType: "mouse" });
      fireEvent.click(await screen.findByRole("menuitemradio", { name: /Studio/ }));
      expect(moveFrontNow).toHaveBeenCalledWith("studio", { park: true });

      // The dialog detaches the clone on the computer change; it is the
      // Studio's form.
      Object.assign(appState, {
        focus: "studio",
        elsewhere: { mac: {} },
        connection: { status: "online" },
      });
      view.rerender(<AddProjectDialog />);
      expect(clones.detachClone).toHaveBeenCalledTimes(1);
      expect(screen.queryByRole("progressbar")).toBeNull();
      expect(screen.getByRole("radio", { name: /Clone repository/ })).toBeDefined();
      expect(screen.getByText(/A project is a folder on Studio\./)).toBeDefined();
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });
});

describe("each opening's own requests (ADR-134)", () => {
  function later<T>() {
    let resolve: (value: T) => void = () => undefined;
    const promise = new Promise<T>((done) => {
      resolve = done;
    });
    return { promise, resolve };
  }
  const picker = () =>
    document.querySelector<HTMLButtonElement>('[data-picker="computer"]') as HTMLButtonElement;
  const cloneFrom = (url: string) => {
    fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
    fireEvent.change(screen.getByRole("textbox", { name: "Repository" }), {
      target: { value: url },
    });
    fireEvent.click(screen.getByRole("button", { name: "Clone" }));
  };

  it("keeps a clone reply for a closed opening on the Mac out of the next opening on the Studio", async () => {
    const before = { ...importState };
    const beforeApp = { ...appState, ui: { ...appState.ui } };
    Object.assign(appState, {
      focus: "mac",
      elsewhere: { studio: {} },
      machines: { mac: { name: "Mac" }, studio: { name: "Studio" } },
    });
    Object.assign(importState, { machine: "mac", starting: false, progress: null });
    const mac = later<{ error: string }>();
    const studio = later<{ error: string }>();
    clones.startClone.mockReturnValueOnce(mac.promise).mockReturnValueOnce(studio.promise);
    const { closeAddProject, pushToast } = await import("@/lib/store/appStore");
    try {
      const view = render(<AddProjectDialog />);
      cloneFrom("acme/api");
      await waitFor(() => expect(clones.startClone).toHaveBeenCalledTimes(1));
      // Closed before the Mac answers, then opened again on the Studio,
      // where another clone is sent.
      appState.ui.addProjectOpen = false;
      view.rerender(<AddProjectDialog />);
      Object.assign(appState, { focus: "studio", elsewhere: { mac: {} } });
      appState.ui.addProjectOpen = true;
      view.rerender(<AddProjectDialog />);
      cloneFrom("acme/web");
      await waitFor(() => expect(picker()).toBeNull());

      // The Mac's refusal is a notice; the Studio's opening stays busy and
      // shows no Mac error.
      await act(async () => mac.resolve({ error: "mac refused" }));
      expect(picker()).toBeNull();
      expect(screen.queryByRole("alert")).toBeNull();
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ title: "Could not clone api", description: "mac refused" }),
      );

      await act(async () => studio.resolve({ error: "studio refused" }));
      expect(picker().disabled).toBe(false);
      expect(screen.getByRole("alert").textContent).toContain("studio refused");
      expect(closeAddProject).not.toHaveBeenCalled();
    } finally {
      Object.assign(importState, before);
      Object.assign(appState, beforeApp);
    }
  });

  it("never lets an Open folder reply for a closed opening close or fill the next one", async () => {
    const beforeApp = { ...appState, ui: { ...appState.ui } };
    const project = {
      id: "prj_code",
      host: "host_box",
      path: "/code",
      name: "code",
      created_at: "2026-12-01T00:00:00Z",
      git: false,
    };
    const first = later<unknown>();
    projectsStore.addProject.mockReturnValueOnce(first.promise);
    const { closeAddProject, pushToast } = await import("@/lib/store/appStore");
    try {
      const view = render(<AddProjectDialog />);
      const add = await screen.findByRole("button", { name: /^Add/ });
      await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
      fireEvent.click(add);
      await waitFor(() => expect(projectsStore.addProject).toHaveBeenCalledTimes(1));
      appState.ui.addProjectOpen = false;
      view.rerender(<AddProjectDialog />);
      // The next opening waits on a new thread of its own.
      appState.ui.addProjectOpen = true;
      beginAddThenThread(() => true);
      view.rerender(<AddProjectDialog />);

      await act(async () => first.resolve({ project }));
      expect(closeAddProject).not.toHaveBeenCalled();
      expect(pendingAdd()?.added).toBeNull();
      expect(pushToast).toHaveBeenCalledWith(expect.objectContaining({ title: "Added code." }));
      const again = screen.getByRole("button", { name: /^Add/ }) as HTMLButtonElement;
      expect(again.disabled).toBe(false);
    } finally {
      Object.assign(appState, beforeApp);
    }
  });
});

describe("AddProjectDialog clone", () => {
  it("clones into the managed folder without asking where", async () => {
    render(<AddProjectDialog />);
    fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));

    expect(screen.queryByRole("list", { name: "Folders" })).toBeNull();
    fireEvent.change(screen.getByRole("textbox", { name: "Repository" }), {
      target: { value: "torvalds/linux" },
    });
    expect(screen.getByText("Clones into ~/rein/linux.")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Clone" }));

    await waitFor(() =>
      expect(clones.startClone).toHaveBeenCalledWith(
        {
          url: "torvalds/linux",
          parent: null,
          folder: null,
        },
        null,
      ),
    );
    expect(await screen.findByRole("alert")).toBeDefined();
  });

  it("lets the user rename a managed clone without choosing a different parent", async () => {
    render(<AddProjectDialog />);
    fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
    const repo = screen.getByRole("textbox", { name: "Repository" });
    const folder = screen.getByRole("textbox", { name: "Folder name" }) as HTMLInputElement;
    fireEvent.change(repo, { target: { value: "acme/website" } });
    expect(folder.value).toBe("website");
    fireEvent.change(folder, { target: { value: "website-acme" } });
    expect(screen.getByText("Clones into ~/rein/website-acme.")).toBeDefined();

    const advanced = screen.getByRole("button", { name: "Advanced" });
    fireEvent.click(advanced);
    expect(await screen.findByText("Clones into /code/website-acme.")).toBeDefined();
    fireEvent.click(advanced);
    expect(screen.getByText("Clones into ~/rein/website-acme.")).toBeDefined();
    fireEvent.keyDown(folder, { key: "Enter" });
    await waitFor(() =>
      expect(clones.startClone).toHaveBeenCalledWith(
        { url: "acme/website", parent: null, folder: "website-acme" },
        null,
      ),
    );
  });

  it("restores automatic naming when the custom folder is cleared", async () => {
    render(<AddProjectDialog />);
    fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
    const repo = screen.getByRole("textbox", { name: "Repository" });
    const folder = screen.getByRole("textbox", { name: "Folder name" }) as HTMLInputElement;
    fireEvent.change(repo, { target: { value: "acme/api" } });
    fireEvent.change(folder, { target: { value: "api-copy" } });
    fireEvent.change(folder, { target: { value: "" } });
    fireEvent.blur(folder);
    fireEvent.change(repo, { target: { value: "acme/server.git" } });
    expect(folder.value).toBe("server");
    fireEvent.click(screen.getByRole("button", { name: "Clone" }));
    await waitFor(() =>
      expect(clones.startClone).toHaveBeenCalledWith(
        { url: "acme/server.git", parent: null, folder: null },
        null,
      ),
    );
  });

  it("keeps Windows separators in clone and new folder previews under ~", async () => {
    const settings = cloneState.settings;
    const home = "C:\\Users\\me";
    const root = `${home}\\rein`;
    cloneState.settings = { managed_root: root, default_managed_root: root };
    projectsStore.browseDirectories.mockResolvedValueOnce({
      listing: { path: home, home, parent: "C:\\Users", entries: [], git: false },
    });
    try {
      render(<AddProjectDialog />);
      await screen.findByDisplayValue("~");
      fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
      fireEvent.change(screen.getByRole("textbox", { name: "Repository" }), {
        target: { value: "https://github.com/acme/website" },
      });
      expect(screen.getByText("Clones into ~\\rein\\website.")).toBeDefined();
      fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
      expect(screen.getByText("Clones into ~\\website.")).toBeDefined();
      fireEvent.click(screen.getByRole("radio", { name: /New folder/ }));
      fireEvent.change(screen.getByRole("textbox", { name: "Name" }), {
        target: { value: "website" },
      });
      expect(screen.getByText("Creates ~\\website and runs git init.")).toBeDefined();
    } finally {
      cloneState.settings = settings;
    }
  });

  it("picks another folder for one clone under Advanced", async () => {
    render(<AddProjectDialog />);
    fireEvent.click(screen.getByRole("radio", { name: /Clone repository/ }));
    fireEvent.change(screen.getByRole("textbox", { name: "Repository" }), {
      target: { value: "acme/api" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    await screen.findByRole("list", { name: "Folders" });
    fireEvent.change(screen.getByRole("textbox", { name: "Folder name" }), {
      target: { value: "api-copy" },
    });
    await waitFor(() => expect(screen.getByText("Clones into /code/api-copy.")).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: "Clone" }));

    await waitFor(() =>
      expect(clones.startClone).toHaveBeenCalledWith(
        {
          url: "acme/api",
          parent: "/code",
          folder: "api-copy",
        },
        null,
      ),
    );
  });

  it("shows a running clone's progress with Cancel", () => {
    cloneState.clones = { cln_1: running() };
    cloneState.watching = "cln_1";
    render(<AddProjectDialog />);

    const bar = screen.getByRole("progressbar", { name: "Cloning linux" });
    expect(bar.getAttribute("aria-valuenow")).toBe("36");
    expect(screen.getByText("Receiving objects · 1.2 GB received · 25 MB/s")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Cancel clone" }));
    expect(clones.cancelClone).toHaveBeenCalledWith("cln_1");
    expect(screen.getByRole("button", { name: "Continue in background" })).toBeDefined();
  });

  it("says why a clone failed and offers to try again", () => {
    cloneState.clones = {
      cln_1: running({
        state: "failed",
        error: {
          code: "invalid_request",
          message: "repository not found",
          hint: "Check the URL.",
        },
      }),
    };
    cloneState.watching = "cln_1";
    render(<AddProjectDialog />);

    expect(screen.getByRole("alert").textContent).toContain("repository not found");
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(clones.forgetClone).toHaveBeenCalledWith("cln_1");
  });
});

describe("AddProjectDialog for a new thread", () => {
  it("names the folder the daemon returned as the project to continue in", async () => {
    const project = {
      id: "prj_api",
      host: "host_box",
      path: "/code",
      name: "code",
      created_at: "2026-12-01T00:00:00Z",
      git: false,
    };
    projectsStore.addProject.mockResolvedValueOnce({ project });
    beginAddThenThread(() => true);
    render(<AddProjectDialog />);
    const add = await screen.findByRole("button", { name: /^Add/ });
    await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(add);
    await waitFor(() => expect(pendingAdd()?.added).toEqual(project));
  });

  it("gives up the new thread when a clone goes to the background", () => {
    cloneState.clones = { cln_1: running() };
    cloneState.watching = "cln_1";
    beginAddThenThread(() => true);
    render(<AddProjectDialog />);
    fireEvent.click(screen.getByRole("button", { name: "Continue in background" }));
    expect(pendingAdd()).toBeNull();
  });
});

describe("joinPath", () => {
  it("uses the separator of the host's path", () => {
    expect(joinPath("/home/me/code/", "repo")).toBe("/home/me/code/repo");
    expect(joinPath("C:\\Users\\me\\Github", "kubeify")).toBe("C:\\Users\\me\\Github\\kubeify");
    expect(joinPath("C:\\", "kubeify")).toBe("C:\\kubeify");
    expect(joinPath("\\\\server\\share", "repo")).toBe("\\\\server\\share\\repo");
  });
});

describe("each computer's folders (ADR-134)", () => {
  const listing = (path: string) => ({
    listing: { path, parent: null, home: "/home/me", entries: [], git: false },
  });
  afterEach(() => {
    projectsStore.browseDirectories.mockImplementation(async () => listing("/code"));
  });

  it("lists the chosen computer's folders, never a slower answer from the one before", async () => {
    const answers: Record<string, (value: unknown) => void> = {};
    projectsStore.browseDirectories.mockImplementation(
      (path, machine) =>
        new Promise((resolve) => {
          answers[`${machine}\u0000${path}`] = resolve;
        }),
    );
    const { result, rerender } = renderHook(
      ({ machine }: { machine: string }) => useFolderBrowser(true, machine),
      { initialProps: { machine: "local" } },
    );
    expect(projectsStore.browseDirectories).toHaveBeenLastCalledWith("~/code", "local");
    // Another computer is chosen before the first one answered.
    rerender({ machine: "machine:studio" });
    expect(projectsStore.browseDirectories).toHaveBeenLastCalledWith("~/code", "machine:studio");
    await act(async () => {
      answers["machine:studio\u0000~/code"]?.(listing("/studio/code"));
    });
    expect(result.current.listing?.path).toBe("/studio/code");
    // The first computer's late answer shows nowhere.
    await act(async () => {
      answers["local\u0000~/code"]?.(listing("/mac/code"));
    });
    expect(result.current.listing?.path).toBe("/studio/code");
    // And a superseded answer never falls back to its home folder.
    expect(projectsStore.browseDirectories).toHaveBeenCalledTimes(2);
  });

  it("shows no folders of the computer before while the chosen one is answering", async () => {
    projectsStore.browseDirectories.mockImplementation(async (_path, machine) =>
      machine === "local" ? listing("/mac/code") : new Promise(() => undefined),
    );
    const { result, rerender } = renderHook(
      ({ machine }: { machine: string }) => useFolderBrowser(true, machine),
      { initialProps: { machine: "local" } },
    );
    await waitFor(() => expect(result.current.listing?.path).toBe("/mac/code"));
    rerender({ machine: "machine:studio" });
    // Nothing to add from until the studio answers, so Add cannot send a
    // Mac folder to the studio.
    expect(result.current.listing).toBeNull();
  });

  describe("a folder's name as it was typed", () => {
    function later<T>() {
      let resolve: (value: T) => void = () => undefined;
      const promise = new Promise<T>((done) => {
        resolve = done;
      });
      return { promise, resolve };
    }
    const field = () => screen.getByLabelText("Folder path") as HTMLInputElement;
    const add = () => screen.getByRole("button", { name: /^Add/ }) as HTMLButtonElement;
    const asked = () => projectsStore.browseDirectories.mock.calls.map(([path]) => path);
    async function open() {
      projectsStore.browseDirectories.mockImplementation(async (path) =>
        listing(path === "~" || path === null ? "/home/me" : path),
      );
      render(<AddProjectDialog />);
      await waitFor(() => expect(add().disabled).toBe(false));
      projectsStore.browseDirectories.mockClear();
    }
    const type = (value: string) => fireEvent.change(field(), { target: { value } });

    it("goes to the computer with its spaces, on Enter and on leaving the field", async () => {
      await open();
      type("/work/app ");
      fireEvent.keyDown(field(), { key: "Enter" });
      await waitFor(() => expect(asked()).toEqual(["/work/app "]));
      await waitFor(() => expect(add().disabled).toBe(false));
      // On screen already: leaving the field asks nothing more.
      fireEvent.blur(field());
      expect(asked()).toHaveLength(1);
      type("/work/ app");
      fireEvent.blur(field());
      await waitFor(() => expect(asked()).toEqual(["/work/app ", "/work/ app"]));
    });

    it("opens the home folder for an empty field", async () => {
      await open();
      type("  ");
      fireEvent.keyDown(field(), { key: "Enter" });
      await waitFor(() => expect(asked()).toEqual(["~"]));
    });

    it("adds nothing while the folder is read, or when it could not be", async () => {
      await open();
      const answer = later<unknown>();
      projectsStore.browseDirectories.mockReturnValueOnce(answer.promise);
      type("/work/gone");
      fireEvent.blur(field());
      expect(add().disabled).toBe(true);
      fireEvent.click(add());
      await act(async () => answer.resolve({ error: "No such folder." }));
      expect(screen.getByText("No such folder.")).toBeTruthy();
      expect(field().value).toBe("/work/gone");
      expect(add().disabled).toBe(true);
      expect(projectsStore.addProject).not.toHaveBeenCalled();
    });

    it("keeps what is typed when an earlier folder's answer lands", async () => {
      await open();
      const answer = later<unknown>();
      projectsStore.browseDirectories.mockReturnValueOnce(answer.promise);
      type("/work/one");
      fireEvent.keyDown(field(), { key: "Enter" });
      type("/work/two");
      await act(async () => answer.resolve(listing("/work/one")));
      expect(field().value).toBe("/work/two");
    });
  });

  it("translates Windows paths before browsing a WSL host (ADR-179)", async () => {
    appState.hosts = { host_box: { name: "Ubuntu", platform: "wsl:Ubuntu" } };
    projectsStore.browseDirectories.mockImplementation(async (path) =>
      listing(path ?? "/home/alice"),
    );
    try {
      render(<AddProjectDialog />);
      const input = (await screen.findByLabelText("Folder path")) as HTMLInputElement;
      await waitFor(() => expect(input.value).toBe("~/code"));
      fireEvent.change(input, { target: { value: "C:\\Users\\alice\\repo" } });
      fireEvent.keyDown(input, { key: "Enter" });
      await waitFor(() =>
        expect(projectsStore.browseDirectories).toHaveBeenCalledWith(
          "/mnt/c/Users/alice/repo",
          undefined,
        ),
      );
      // The listing's answer rewrites the field when it lands; let it land
      // before typing the next path, or a late answer overwrites it.
      await act(async () => {
        await projectsStore.browseDirectories.mock.results.at(-1)?.value;
      });
      await waitFor(() => expect(input.value).toBe("/mnt/c/Users/alice/repo"));
      fireEvent.change(input, {
        target: { value: "\\\\wsl.localhost\\Ubuntu\\home\\alice\\app" },
      });
      fireEvent.keyDown(input, { key: "Enter" });
      await waitFor(() =>
        expect(projectsStore.browseDirectories).toHaveBeenCalledWith("/home/alice/app", undefined),
      );
    } finally {
      appState.hosts = { host_box: { name: "box" } };
    }
  });

  it("handles Files-only Explorer folder drops via desktop native drop and URI drops with UNC, spaces and Unicode (ADR-179)", async () => {
    const { setWslShellForTests } = await import("@/lib/platform/wslShell");
    let nativeDropListener: ((paths: string[]) => void) | null = null;
    setWslShellForTests({
      state: async () => ({
        available: true,
        wslOnly: false,
        wslOnlyDistro: null,
        activePrimaryDistro: null,
        restartRequired: false,
        fallbackNotice: null,
        desktopVersion: "2.7.0",
        distros: [],
      }),
      installAll: async () => {
        throw new Error("unused");
      },
      installDistro: async () => {
        throw new Error("unused");
      },
      updateAll: async () => {
        throw new Error("unused");
      },
      setWslOnly: async () => {
        throw new Error("unused");
      },
      relaunch: async () => undefined,
      translatePath: async (_d, path) => {
        if (path === "C:\\Users\\alice\\My Projects\\日本語") {
          return "/mnt/c/Users/alice/My Projects/日本語";
        }
        if (path === "\\\\wsl.localhost\\Ubuntu\\home\\alice\\my repo") {
          return "/home/alice/my repo";
        }
        return path;
      },
      dismissFallback: async () => {
        throw new Error("unused");
      },
      onState: () => () => {},
      onNativeDrop: (listener) => {
        nativeDropListener = listener;
        return () => {
          nativeDropListener = null;
        };
      },
    });

    appState.hosts = { host_box: { name: "Ubuntu", platform: "wsl:Ubuntu" } };
    projectsStore.browseDirectories.mockImplementation(async (path) =>
      listing(path ?? "/home/alice"),
    );

    try {
      render(<AddProjectDialog />);
      await screen.findByLabelText("Folder path");
      const section = screen.getByRole("region", { name: "Folders" });

      // 1. Files-only HTML5 drop (WebView2 withholds folder path) prevents navigation,
      //    and the desktop shell's native drop event supplies the real OS path.
      const filesOnlyDrop = new Event("drop", { bubbles: true, cancelable: true });
      Object.defineProperty(filesOnlyDrop, "dataTransfer", {
        value: {
          types: ["Files"],
          files: [new File([], "日本語", { type: "" })],
          getData: () => "",
        },
      });
      fireEvent(section, filesOnlyDrop);
      expect(filesOnlyDrop.defaultPrevented).toBe(true);

      await act(async () => {
        nativeDropListener?.(["C:\\Users\\alice\\My Projects\\日本語"]);
      });
      await waitFor(() =>
        expect(projectsStore.browseDirectories).toHaveBeenCalledWith(
          "/mnt/c/Users/alice/My Projects/日本語",
          undefined,
        ),
      );

      // 2. HTML5 drop carrying UNC `file://wsl.localhost/...` with spaces
      const uncDrop = new Event("drop", { bubbles: true, cancelable: true });
      Object.defineProperty(uncDrop, "dataTransfer", {
        value: {
          types: ["text/uri-list"],
          files: [],
          getData: (type: string) =>
            type === "text/uri-list" ? "file://wsl.localhost/Ubuntu/home/alice/my%20repo" : "",
        },
      });
      fireEvent(section, uncDrop);
      expect(uncDrop.defaultPrevented).toBe(true);
      await waitFor(() =>
        expect(projectsStore.browseDirectories).toHaveBeenCalledWith(
          "/home/alice/my repo",
          undefined,
        ),
      );
    } finally {
      setWslShellForTests(null);
      appState.hosts = { host_box: { name: "box" } };
    }
  });
});
