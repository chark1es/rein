// @vitest-environment jsdom

import { act, cleanup, render, screen } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type { ClientRequest, SkillInventory } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { expectSkeletonLoad } from "@/test/loading";
import { ManagedReviewDialog } from "./ManagedSkills";
import { SkillImportDialog } from "./SkillDialogs";
import { loadSkills, resetSkillsStore, setSkillsRequesterForTests } from "./store";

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
