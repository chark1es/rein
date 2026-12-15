// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HostSummary, Project, ThreadSummary } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";

type Slice = {
  hosts: Record<string, HostSummary>;
  localHostId: string | null;
  threads: Record<string, ThreadSummary>;
};

const mock = vi.hoisted(() => ({
  state: {
    focus: null as string | null,
    elsewhere: {} as Record<string, Slice>,
    machines: {} as Record<string, { name: string }>,
    hosts: {} as Record<string, HostSummary>,
    localHostId: "host_local" as string | null,
    threads: {} as Record<string, ThreadSummary>,
    ui: {
      newThreadChooserOpen: true,
      addProjectOpen: false,
      route: { kind: "inbox" } as { kind: string; threadId?: string },
    },
  },
  projects: [] as Project[],
  /** Each other computer's registered projects. */
  elsewhereProjects: {} as Record<string, Project[]>,
  openNewThread: vi.fn(),
  openNewThreadOn: vi.fn(),
  openNewChat: vi.fn(),
  openAddProject: vi.fn(),
  closeNewThreadChooser: vi.fn(),
}));

// What a moving draft takes along (its group) has its own test, on the real
// store (groups.store.test.ts).
// The draft's group is groups.ts's to carry (its own tests); here a move is
// the store's, with nothing to carry.
vi.mock("@/features/threads/groups", async () => {
  const store = await import("@/lib/store/appStore");
  return {
    draftGroupTo: () => ({}),
    moveDraftTo: (place: Parameters<typeof store.openNewThreadOn>[0], extra = {}) =>
      store.openNewThreadOn(place, extra),
    moveDraftToChat: () => store.openNewChat(() => ({})),
    moveDraftAfterAdd:
      () =>
      ({ host, workspace, machine }: { host: string; workspace: string; machine: string | null }) =>
        store.openNewThreadOn({ machine: machine ?? "local", host, workspace }, {}),
  };
});

vi.mock("@/lib/store/appStore", () => ({
  connectedMachines: (state: typeof mock.state) =>
    state.focus === null ? [] : [state.focus, ...Object.keys(state.elsewhere)],
  sliceFor: (key: string | null, state: typeof mock.state) =>
    key === null || key === state.focus ? state : state.elsewhere[key],
  useApp: (selector: (state: unknown) => unknown) => selector(mock.state),
  openNewThread: mock.openNewThread,
  openNewThreadOn: mock.openNewThreadOn,
  openNewChat: mock.openNewChat,
  openAddProject: mock.openAddProject,
  closeNewThreadChooser: mock.closeNewThreadChooser,
  getState: () => mock.state,
}));

vi.mock("@/hooks/use-inbox-input", async () => {
  const { mergedRows } = await import("@/lib/store/machines");
  return {
    machineName: (key: string, name: string | undefined) => name ?? key,
    useInboxInput: () => mergedRows(mock.state),
  };
});

vi.mock("@/features/projects/store", async (importOriginal) => {
  const real = await importOriginal<typeof import("@/features/projects/store")>();
  const lists = () => ({
    [mock.state.focus ?? "local"]: {
      projects: mock.projects,
      loaded: true,
      failed: false,
      host: "host_local",
      home: "/home/me",
    },
    ...Object.fromEntries(
      Object.entries(mock.elsewhereProjects).map(([key, projects]) => [
        key,
        { projects, loaded: true, failed: false, host: "host_local", home: "/home/me" },
      ]),
    ),
  });
  return {
    placesOf: real.placesOf,
    shortPath: real.shortPath,
    useProjects: (selector: (value: unknown) => unknown) =>
      selector({ projects: mock.projects, home: "/home/me", byMachine: lists() }),
    useProjectGroups: (visible: ThreadSummary[], all: ThreadSummary[], enabled: boolean) =>
      enabled
        ? real.sidebarProjects({
            visible,
            all,
            placed: real.placedProjects(lists(), [
              mock.state.focus ?? "local",
              ...Object.keys(mock.state.elsewhere),
            ]),
            front: mock.state.focus,
            prefs: { projectSort: "activity", threadSort: "activity", order: [] },
          })
        : [],
  };
});

import {
  DraftHero,
  DraftHeroProjectHeading,
  fitName,
  PhoneDraftHero,
  useDockTransition,
} from "./DraftHero";

await ensureNamespaces(["commands", "dialogs"]);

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

function project(id: string, path: string): Project {
  return {
    id,
    host: "host_local",
    path,
    name: path.split("/").at(-1) ?? path,
    created_at: "2026-11-01T00:00:00Z",
    git: true,
  };
}

/** Gives every element of `selector` the width `width`, and all others `rest`. */
function widths(rest: number, sizes: Record<string, number>) {
  return vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    const match = Object.entries(sizes).find(([selector]) => this.matches(selector));
    const width = match ? match[1] : rest;
    return {
      width,
      height: 30,
      top: 0,
      left: 0,
      right: width,
      bottom: 30,
      x: 0,
      y: 0,
      toJSON() {},
    };
  });
}

/** Opens the heading's picker for the project named `name`. */
async function openPicker(name: string): Promise<HTMLElement> {
  const trigger = screen.getByRole("button", { name: `Change project (${name})` });
  await act(async () => {
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
  });
  return screen.findByRole("listbox", { name: "New thread in…" });
}

/** The option the search field points at, by its text. */
function active(): string | null {
  const input = screen.getByRole("combobox");
  const id = input.getAttribute("aria-activedescendant");
  return id ? (document.getElementById(id)?.textContent ?? null) : null;
}

beforeEach(() => {
  cleanup();
  mock.state.hosts = { host_local: host("host_local", "atlas") };
  mock.state.localHostId = "host_local";
  mock.state.threads = {};
  mock.state.ui.newThreadChooserOpen = false;
  mock.state.ui.route = { kind: "inbox" };
  mock.projects = [project("p_api", "/home/me/code/api"), project("p_web", "/home/me/code/web")];
  mock.state.focus = null;
  mock.state.elsewhere = {};
  mock.state.machines = {};
  mock.elsewhereProjects = {};
  mock.openNewThread.mockReset();
  mock.openNewThreadOn.mockReset();
  mock.closeNewThreadChooser.mockReset();
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe("DraftHero", () => {
  it("asks what to build in the project, with the project as its picker", () => {
    render(
      <DraftHero
        mode="project"
        projectName="api"
        target={{ host: "host_local", workspace: "/home/me/code/api" }}
      />,
    );
    const heading = screen.getByRole("heading", { level: 1 });
    expect(heading.textContent).toContain("What should we build in");
    expect(within(heading).getByRole("button", { name: "Change project (api)" }).textContent).toBe(
      "api",
    );
  });

  it("asks what to work on over a No project picker for a chat", () => {
    render(<DraftHero mode="chat" projectName="No project" target={null} />);
    expect(screen.getByRole("heading", { level: 1, name: "What should we work on?" })).toBeTruthy();
    // The picker sits on the line under the heading, not in it.
    const picker = screen.getByRole("button", { name: "Change project (No project)" });
    expect(picker.closest("h1")).toBeNull();
    expect(screen.queryByRole("button", { name: "or start without a project" })).toBeNull();
  });

  it("reads '‹Choose a project› to start' before a project is chosen", () => {
    render(<DraftHero mode="choose" projectName="Choose a project" target={null} />);
    const heading = screen.getByRole("heading", { level: 1 });
    expect(heading.textContent).toBe("Choose a project to start");
    expect(within(heading).getByRole("button", { name: /Change project/ })).toBeTruthy();
  });

  it("offers to start without a project under a project's heading", () => {
    const start = vi.fn();
    render(
      <DraftHero
        mode="project"
        projectName="api"
        target={{ host: "host_local", workspace: "/home/me/code/api" }}
        onStartWithoutProject={start}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "or start without a project" }));
    expect(start).toHaveBeenCalledOnce();
  });

  it("opens the project list from the heading, on the draft's project", async () => {
    render(
      <DraftHero
        mode="project"
        projectName="web"
        target={{ host: "host_local", workspace: "/home/me/code/web" }}
      />,
    );
    await act(async () => {
      fireEvent.pointerDown(screen.getByRole("button", { name: "Change project (web)" }));
      fireEvent.click(screen.getByRole("button", { name: "Change project (web)" }));
    });
    const list = await screen.findByRole("listbox", { name: "New thread in…" });
    const rows = within(list)
      .getAllByRole("option")
      .map((row) => row.textContent ?? "");
    expect(rows).toEqual(["api", "web", "Add project…"]);
    // "No project" is the line under the heading, never a row.
    expect(rows.some((row) => row.includes("No project"))).toBe(false);
    // Rendered on the page, not inside the heading it opens from.
    expect(list.closest("h1")).toBeNull();

    fireEvent.click(within(list).getByRole("option", { name: /api/ }));
    expect(mock.openNewThreadOn).toHaveBeenCalledWith(
      expect.objectContaining({ host: "host_local", workspace: "/home/me/code/api" }),
      expect.anything(),
    );
    await act(async () => {});
    expect(screen.queryByRole("listbox", { name: "New thread in…" })).toBeNull();
  });
  it("marks the draft's own computer's project when two computers share a host id and folder", async () => {
    // The Mac and the studio both call their daemon's host `host_local` and
    // both have ~/code/api; the studio's is newer, so it sorts first.
    mock.state.focus = "local";
    mock.state.machines = { local: { name: "Mac" }, "machine:m2": { name: "Studio" } };
    mock.projects = [
      { ...project("p_api", "/home/me/code/api"), created_at: "2026-10-01T00:00:00Z" },
    ];
    mock.state.elsewhere = {
      "machine:m2": {
        hosts: { host_local: host("host_local", "studio") },
        localHostId: "host_local",
        threads: {},
      },
    };
    mock.elsewhereProjects = {
      "machine:m2": [
        { ...project("p_api2", "/home/me/code/api"), created_at: "2026-12-01T00:00:00Z" },
      ],
    };
    render(
      <DraftHero
        mode="project"
        projectName="api"
        target={{ machine: "local", host: "host_local", workspace: "/home/me/code/api" }}
      />,
    );
    await openPicker("api");
    expect(active()).toContain("Mac");
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" });
    await act(async () => {});
    expect(mock.openNewThreadOn).toHaveBeenCalledWith(
      { machine: "local", host: "host_local", workspace: "/home/me/code/api" },
      expect.anything(),
    );
  });

  it("walks only the rows it shows with the arrow keys, Home and End", async () => {
    render(
      <DraftHero
        mode="project"
        projectName="web"
        target={{ host: "host_local", workspace: "/home/me/code/web" }}
      />,
    );
    await openPicker("web");
    const input = screen.getByRole("combobox");
    fireEvent.keyDown(input, { key: "Home" });
    expect(active()).toBe("api");
    // Next is web: the hidden "No project" row is not in the way.
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(active()).toBe("web");
    fireEvent.keyDown(input, { key: "End" });
    expect(active()).toBe("Add project…");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(active()).toBe("web");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(active()).toBe("api");
    fireEvent.keyDown(input, { key: "Enter" });
    await act(async () => {});
    expect(mock.openNewThreadOn).toHaveBeenCalledWith(
      expect.objectContaining({ workspace: "/home/me/code/api" }),
      expect.anything(),
    );
  });
});

describe("the project's name", () => {
  /** The name's box: `scroll` wide inside `client`. */
  function sized(scroll: number, client: number) {
    vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.matches("[data-draft-project-trigger] > span") ? scroll : 0;
    });
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.matches("[data-draft-project-trigger] > span") ? client : 0;
    });
  }

  async function focusTrigger(name: string) {
    fireEvent.keyDown(document.body, { key: "Tab" });
    await act(async () => {
      screen.getByRole("button", { name: `Change project (${name})` }).focus();
    });
  }

  it("reads in its own direction", () => {
    render(<DraftHero mode="project" projectName="مشروع" target={null} />);
    const trigger = screen.getByRole("button", { name: "Change project (مشروع)" });
    expect(trigger.querySelector("span")?.getAttribute("dir")).toBe("auto");
  });

  it("shows the full name in a tooltip when it is cut off", async () => {
    sized(400, 120);
    const name = "a-project-with-a-very-long-name-indeed";
    render(<DraftHero mode="project" projectName={name} target={null} />);
    await focusTrigger(name);
    const tip = await screen.findByRole("tooltip");
    expect(tip.textContent).toBe(name);
  });

  it("shows no tooltip when the whole name fits", async () => {
    sized(40, 120);
    render(<DraftHero mode="project" projectName="api" target={null} />);
    await focusTrigger("api");
    await act(async () => new Promise((resolve) => setTimeout(resolve, 400)));
    expect(screen.queryByRole("tooltip")).toBeNull();
  });
});

describe("DraftHeroProjectHeading", () => {
  it("is one inline sentence when it fits its box", () => {
    widths(800, { ".q-hero-measure-in": 420 });
    render(<DraftHeroProjectHeading projectName="api">picker</DraftHeroProjectHeading>);
    const box = document.querySelector(".q-hero-head");
    expect(box?.getAttribute("data-inline")).toBe("true");
  });

  it("stacks 'What should we build?' over the picker when the sentence does not fit", () => {
    widths(300, { ".q-hero-measure-in": 420 });
    render(
      <DraftHeroProjectHeading projectName="a-long-project-name">picker</DraftHeroProjectHeading>,
    );
    const box = document.querySelector(".q-hero-head");
    expect(box?.getAttribute("data-inline")).toBe("false");
    expect(box?.querySelector(".q-hero-stacked")?.textContent).toBe("What should we build?");
  });

  it("keeps the sentence one string, with the project where its placeholder was", () => {
    widths(800, {});
    render(<DraftHeroProjectHeading projectName="api">PICKER</DraftHeroProjectHeading>);
    const inline = [...document.querySelectorAll("h1 .q-hero-inline")].map((el) => el.textContent);
    expect(inline).toEqual(["What should we build in", "?"]);
  });
});

describe("PhoneDraftHero", () => {
  it("puts 'in ‹project›?' on its own line and opens the full chooser", () => {
    render(<PhoneDraftHero mode="project" projectName="api" />);
    const heading = screen.getByRole("heading", { level: 1 });
    expect(heading.querySelector(".q-ph-hero-line")?.textContent).toBe("in api?");
    fireEvent.click(within(heading).getByRole("button", { name: "Change project (api)" }));
    expect(mock.openNewThread).toHaveBeenCalledWith();
  });
});

/** A composer that sits at 400 px, or at 800 px once docked (as its committed DOM says). */
function Composer({ docked }: { docked: boolean }) {
  const ref = useDockTransition(docked);
  return <div ref={ref} data-docked={docked ? "" : undefined} />;
}

describe("useDockTransition", () => {
  let animate: ReturnType<typeof vi.fn>;
  let cancel: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    cancel = vi.fn();
    animate = vi.fn(() => ({ cancel }));
    Object.defineProperty(HTMLElement.prototype, "animate", {
      configurable: true,
      value: animate,
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      const top = this.hasAttribute("data-docked") ? 800 : 400;
      return { top, left: 0, right: 0, bottom: 0, width: 0, height: 0, x: 0, y: 0 } as DOMRect;
    });
  });

  afterEach(() => {
    Reflect.deleteProperty(HTMLElement.prototype, "animate");
    Reflect.deleteProperty(window, "matchMedia");
  });

  it("slides the composer from where it was to the bottom", () => {
    const view = render(<Composer docked={false} />);
    view.rerender(<Composer docked />);
    expect(animate).toHaveBeenCalledOnce();
    expect(animate.mock.calls[0]?.[0]).toEqual([
      { transform: "translateY(-400px)" },
      { transform: "none" },
    ]);
  });

  it("stops a slide that is still running when the dock changes again", () => {
    const view = render(<Composer docked={false} />);
    view.rerender(<Composer docked />);
    view.rerender(<Composer docked={false} />);
    expect(cancel).toHaveBeenCalledOnce();
    expect(animate).toHaveBeenCalledTimes(2);
  });

  it("moves without a slide under reduced motion", () => {
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      value: (query: string) => ({ matches: query.includes("reduce") }),
    });
    const view = render(<Composer docked={false} />);
    view.rerender(<Composer docked />);
    expect(animate).not.toHaveBeenCalled();
  });
});

describe("fitName", () => {
  // Characters 12 px wide; an 8 px ellipsis.
  const rights = Array.from({ length: 20 }, (_, index) => (index + 1) * 12);
  const name = "abcdefghijklmnopqrst";

  it("keeps a name that fits whole", () => {
    expect(fitName(name, rights, 8, 240)).toBe(name);
  });

  it("shortens to what fits with the ellipsis, so its box ends where its text does", () => {
    // Seven characters (84 px) and the ellipsis (92 px) fit in 100 px.
    expect(fitName(name, rights, 8, 100)).toBe("abcdefg…");
  });

  it("keeps at least the ellipsis when not even one character fits", () => {
    expect(fitName(name, rights, 8, 10)).toBe("…");
  });
});
