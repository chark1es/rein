// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { Project, ProjectFoldersRequest, WorktreeRequest } from "@/gen";
import type { ReinClient } from "@/lib/client/client";
import { MockProjectFolders } from "@/lib/client/mockProjectFolders";
import { ensureNamespaces } from "@/lib/i18n";
import { installPopupStubs } from "@/test/popups";

const toasts: string[] = [];
vi.mock("@/lib/toast", () => ({
  pushToast: (toast: { title: string }) => {
    toasts.push(toast.title);
    return "toast";
  },
}));

import { useDraftFolders } from "./DraftFolders";
import { ProjectFoldersSettings } from "./ProjectFoldersSettings";
import { resetProjectFoldersForTests } from "./store";

await ensureNamespaces(["settings", "dialogs"]);
installPopupStubs();

const project: Project = {
  id: "prj_1",
  host: "host_1",
  path: "/home/you/code/api",
  name: "api",
  git: true,
  created_at: "2026-12-26T00:00:00.000Z",
};

let daemon: MockProjectFolders;
let offline = false;
/** Another device saves first. */
let overtaken = false;

function client(supported = true): ReinClient {
  return {
    projectFolders: supported,
    request: async (body: { request: ProjectFoldersRequest }) => {
      if (offline) throw new Error("offline");
      if (overtaken && body.request.type === "set") {
        overtaken = false;
        daemon.answer({ ...body.request, folders: [] });
      }
      const view = daemon.answer(body.request);
      if (!view) throw new Error("conflict");
      return { type: "project_folders", view };
    },
  } as unknown as ReinClient;
}

function seed(): void {
  daemon.answer({
    type: "set",
    host: project.host,
    project_id: project.id,
    revision: 0,
    folders: [
      { path: "/home/you/code/web", access: "read_write", included: true },
      { path: "/home/you/designs", access: "read_only", included: false },
    ],
  });
}

function saved() {
  return daemon.answer({ type: "get", host: project.host, project_id: project.id })?.folders;
}

beforeEach(() => {
  daemon = new MockProjectFolders();
  offline = false;
  overtaken = false;
  toasts.length = 0;
  resetProjectFoldersForTests();
});
afterEach(cleanup);

describe("a project's folders in Settings", () => {
  it("adds a folder, makes it read only and removes it", async () => {
    const app = client();
    render(<ProjectFoldersSettings project={project} client={app} projects={[project]} />);
    const path = await screen.findByLabelText("Folder to add");
    fireEvent.change(path, { target: { value: "~/code/web" } });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    await screen.findByText("web");
    expect(saved()).toMatchObject([{ path: "/home/you/code/web", access: "read_write" }]);

    fireEvent.click(screen.getByRole("switch", { name: "Include web in new threads" }));
    await waitFor(() => expect(saved()?.[0]?.included).toBe(false));

    fireEvent.click(screen.getByRole("button", { name: "Remove web from this project" }));
    await waitFor(() => expect(saved()).toEqual([]));
  });

  it("shows what the computer keeps when another device saved first", async () => {
    seed();
    render(<ProjectFoldersSettings project={project} client={client()} projects={[project]} />);
    await screen.findByText("web");
    overtaken = true;
    fireEvent.click(screen.getByRole("switch", { name: "Include web in new threads" }));
    await waitFor(() => expect(screen.queryByText("web")).toBeNull());
    expect(toasts).toEqual(["Couldn't read or save the project's folders"]);
  });

  it("shows nothing for an older daemon", () => {
    const { container } = render(
      <ProjectFoldersSettings project={project} client={client(false)} projects={[project]} />,
    );
    expect(container.textContent).toBe("");
  });
});

let request: () => Promise<WorktreeRequest | null>;
function Draft({ app }: { app: ReinClient }) {
  const folders = useDraftFolders({ client: app, project, worktree: true, disabled: false });
  request = folders.request;
  return <>{folders.control}</>;
}

describe("the folders of a new worktree thread", () => {
  it("starts with the included ones and sends what the person ticks", async () => {
    seed();
    render(<Draft app={client()} />);
    const trigger = await screen.findByRole("button", { name: "Folders: 1 of 2" });
    const [web, designs] = saved()?.map((folder) => folder.id) ?? [];
    expect(await request()).toEqual({ folders: [web] });

    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("checkbox", { name: "designs" }));
    await waitFor(async () => expect(await request()).toEqual({ folders: [web, designs] }));
    fireEvent.click(screen.getByRole("checkbox", { name: "designs" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "web" }));
    // The project alone keeps the form every daemon reads.
    await waitFor(async () => expect(await request()).toBe(true));
  });

  it("sends the plain form to an older daemon", async () => {
    render(<Draft app={client(false)} />);
    expect(screen.queryByRole("button")).toBeNull();
    expect(await request()).toBe(true);
  });

  it("does not start when the folders cannot be read", async () => {
    offline = true;
    await act(async () => {
      render(<Draft app={client()} />);
    });
    let answer: WorktreeRequest | null = true;
    await act(async () => {
      answer = await request();
    });
    expect(answer).toBeNull();
    expect(toasts).toContain("Couldn't read or save the project's folders");
  });
});
