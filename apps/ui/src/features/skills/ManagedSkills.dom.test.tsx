// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type { ClientRequest, ResponseBody, SkillInventory } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { type KeptHosts, setKeptHosts } from "@/lib/keptHost";
import { getClient, getState, store } from "@/lib/store/appStore";
import { frontOwner } from "@/lib/store/pageOwner";
import { expectSkeletonLoad } from "@/test/loading";
import { stubPopupApis } from "@/test/popups";
import { ManagedReviewDialog } from "./ManagedSkills";
import { SkillAddDialog, SkillImportDialog } from "./SkillDialogs";
import {
  commitSkillImport,
  loadSkills,
  resetSkillsStore,
  setSkillsManaged,
  setSkillsRequesterForTests,
} from "./store";

await ensureNamespaces(["dialogs", "library"]);

beforeAll(() => {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

beforeEach(() => {
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  cleanup();
  setSkillsRequesterForTests(null);
});

const managedInventory: SkillInventory = {
  skills: [],
  harnesses: [],
  sync: null,
  managed: true,
  managed_labs: true,
  disabled: [],
  shared_root: null,
  links: true,
  duplicates: [],
  twins: [],
};

describe("managed-mode dialogs", () => {
  // P2 (#13): the review scans once per opening, even under StrictMode.
  it("scans the harness folders once when the review opens", async () => {
    const sent: ClientRequest["type"][] = [];
    setSkillsRequesterForTests((request) => {
      sent.push(request.type);
      return Promise.resolve({ type: "skills_managed_preview", preview: { foreign: [] } });
    });

    await act(async () => {
      render(
        <StrictMode>
          <ManagedReviewDialog open onClose={() => undefined} />
        </StrictMode>,
      );
    });

    expect(sent.filter((type) => type === "skills_managed_preview")).toHaveLength(1);
    expect(await screen.findByText("Every skill folder is already managed by rein.")).toBeTruthy();
  });

  // P2 (#11): in managed mode the import dialog does not offer a switch the
  // daemon would ignore.
  it("replaces the take-over switch with a note in managed mode", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({ type: "skills", inventory: managedInventory })
        : request.type === "skills_import_preview"
          ? Promise.resolve({
              type: "skills_import_preview",
              preview: { candidates: [], conflicts: 0, duplicates: 0 },
            })
          : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
    await loadSkills();

    await act(async () => {
      render(<SkillImportDialog open onClose={() => undefined} />);
    });

    expect(screen.queryByRole("checkbox")).toBeNull();
    expect(
      screen.getByText(
        "rein manages your skill folders, so every folder you bring in is taken over.",
      ),
    ).toBeTruthy();
  });
});

describe("folder scans", () => {
  const never = () => new Promise<never>(() => undefined);

  it("draws candidate rows while the import dialog scans, and its button never says Working", async () => {
    setSkillsRequesterForTests((request) =>
      request.type === "skills_import_preview" ? never() : Promise.resolve(undefined as never),
    );
    await act(async () => {
      render(<SkillImportDialog open onClose={() => undefined} />);
    });
    const dialog = screen.getByRole("dialog");
    await expectSkeletonLoad("Scanning the harness folders…", dialog);
    expect(dialog.textContent).not.toMatch(/Working/);
    // Nothing is counted yet: a plain, disabled Add, never "Add 0 skills".
    const add = screen.getByRole("button", { name: "Add" }) as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    expect(dialog.textContent).not.toMatch(/Add 0/);
    expect(dialog.querySelectorAll(".q-li [data-slot='skeleton']").length).toBeGreaterThan(5);
  });

  it("draws review rows while the managed review scans", async () => {
    setSkillsRequesterForTests(() => never());
    await act(async () => {
      render(<ManagedReviewDialog open onClose={() => undefined} />);
    });
    await expectSkeletonLoad("Scanning harness folders…", screen.getByRole("dialog"));
  });
});

/** Two computers can have the same host name, folders and skills (ADR-321). */
describe("a preview of the computer that was in front", () => {
  let front = "paired:a";
  const sent: ClientRequest[] = [];
  const bring = (computer: string) =>
    act(async () => {
      front = computer;
      store.setState({ ...getState() });
    });
  const answer = (request: ClientRequest): ResponseBody => {
    sent.push(request);
    const name = `of ${front.slice("paired:".length)}`;
    switch (request.type) {
      case "skills_import_preview": {
        const found = { id: "1", name, description: "", version: "v1", source_path: "/s" };
        const state = { harness: "codex" as const, conflict: null, duplicate: false };
        const candidates = [{ ...found, ...state, managed: false }];
        return { type: request.type, preview: { candidates, conflicts: 0, duplicates: 0 } };
      }
      case "skills_managed_preview":
        return { type: request.type, preview: { foreign: [] } };
      case "skills_import_commit":
        return { type: "ack" };
      case "skills_list":
        return { type: "skills", inventory: managedInventory };
      default:
        return { type: "skill_conflicts", conflicts: [] };
    }
  };
  const types = () => sent.map(({ type }) => type);

  beforeEach(() => {
    front = "paired:a";
    sent.length = 0;
    setKeptHosts({ ofComputer: () => front, front: () => "local" } as unknown as KeptHosts);
    setSkillsRequesterForTests(async (request) => answer(request));
  });
  afterEach(() => setKeptHosts(null));

  it("gives way to a scan of the one that took its place", async () => {
    render(<SkillImportDialog open onClose={() => undefined} />);
    expect(await screen.findByText("of a")).toBeTruthy();
    await bring("paired:b");
    expect(await screen.findByText("of b")).toBeTruthy();
    expect(screen.queryByText("of a")).toBeNull();
    expect(types().filter((type) => type === "skills_import_preview")).toHaveLength(2);
    // An ordinary change of the app scans nothing again.
    await bring("paired:b");
    expect(types().filter((type) => type === "skills_import_preview")).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: /1 skill/ }));
    await waitFor(() => expect(types()).toContain("skills_import_commit"));
  });

  it("scans again for the choice of folders to manage as well", async () => {
    render(<ManagedReviewDialog open onClose={() => undefined} />);
    await waitFor(() => expect(types()).toEqual(["skills_managed_preview"]));
    await bring("paired:b");
    await waitFor(() =>
      expect(types()).toEqual(["skills_managed_preview", "skills_managed_preview"]),
    );
  });

  it("is never carried out on another one", async () => {
    const owner = frontOwner();
    front = "paired:b";
    expect(await commitSkillImport(["1"], { owner })).toBe(false);
    expect(await setSkillsManaged({ enabled: true, choices: [], owner })).toBe(false);
    expect(sent).toEqual([]);
    expect(await commitSkillImport(["1"], { owner: frontOwner() })).toBe(true);
    expect(types()).toContain("skills_import_commit");
  });
});

it("keeps a package typed for the computer before this one, and installs it nowhere", async () => {
  stubPopupApis();
  const sent: string[] = [];
  setSkillsRequesterForTests(async (request) => {
    sent.push(request.type);
    return { type: "skill_conflicts", conflicts: [] };
  });
  const answers = (computer: number) =>
    Object.defineProperty(getClient(), "computer", { configurable: true, value: computer });
  answers(1);
  render(<SkillAddDialog open onClose={() => undefined} />);
  const field = screen.getByPlaceholderText("vercel-labs/agent-skills") as HTMLInputElement;
  fireEvent.change(field, { target: { value: "acme/skills" } });
  const add = () => screen.getByRole("button", { name: "Add skill" }) as HTMLButtonElement;
  expect(add().disabled).toBe(false);
  await act(async () => {
    answers(2);
    store.setState({ ...getState() });
  });
  expect(screen.getByRole("alert").textContent).toContain("This is another computer now.");
  expect(field.value).toBe("acme/skills");
  expect(add().disabled).toBe(true);
  fireEvent.click(add());
  expect(sent).toEqual([]);
  Reflect.deleteProperty(getClient(), "computer");
});
