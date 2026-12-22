// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type { ClientRequest, SkillDisabledEntry, SkillInventory } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { DisabledSkills } from "./ManagedSkills";
import { loadSkills, resetSkillsStore, setSkillsRequesterForTests } from "./store";

await ensureNamespaces(["common", "dialogs", "library", "shell"]);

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

function entry(id: string, extra: Partial<SkillDisabledEntry> = {}): SkillDisabledEntry {
  return {
    id,
    name: id,
    harnesses: ["claude_code"],
    original_path: `/home/you/.claude/skills/${id}`,
    link: false,
    ...extra,
  } as SkillDisabledEntry;
}

function inventory(disabled: SkillDisabledEntry[], managed = false): SkillInventory {
  return {
    skills: [],
    harnesses: [],
    sync: null,
    managed,
    managed_labs: true,
    disabled,
    shared_root: null,
    links: true,
    duplicates: [],
    twins: [],
  };
}

type Action = Extract<ClientRequest, { type: "skills_disabled_action" }>;

/** A daemon that keeps the moved-aside list and refuses the ids in `refuse`. */
async function daemon(entries: SkillDisabledEntry[], refuse: string[] = [], managed = false) {
  let left = entries;
  const sent: Action[] = [];
  let open = 0;
  let overlapped = false;
  setSkillsRequesterForTests(async (request) => {
    if (request.type === "skills_conflicts") return { type: "skill_conflicts", conflicts: [] };
    if (request.type === "skills_disabled_action") {
      sent.push(request);
      open += 1;
      overlapped ||= open > 1;
      await Promise.resolve();
      open -= 1;
      if (refuse.includes(request.entry_id)) throw new Error("The folder is in use.");
      left = left.filter((row) => row.id !== request.entry_id);
    }
    return { type: "skills", inventory: inventory(left, managed) };
  });
  await loadSkills();
  render(<DisabledSkills />);
  return { sent, overlapped: () => overlapped };
}

const box = (name: string) => screen.getByRole("checkbox", { name: `Select ${name}` });
const all = () => screen.getByRole("checkbox", { name: "Select all moved-aside skills" });
const press = async (name: string) => {
  // The toolbar's button comes before the rows' own.
  const button = screen.getAllByRole("button", { name })[0] as HTMLElement;
  await act(async () => {
    fireEvent.click(button);
  });
};

beforeEach(() => {
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  cleanup();
  setSkillsRequesterForTests(null);
});

describe("Moved aside selection", () => {
  it("selects all, ranges with shift and clears with Escape", async () => {
    await daemon([entry("a"), entry("b"), entry("c"), entry("d")]);

    fireEvent.click(box("a"));
    expect(all().getAttribute("aria-checked")).toBe("mixed");
    fireEvent.click(box("c"), { shiftKey: true });
    expect(screen.getByRole("heading", { name: "3 selected" })).toBeTruthy();
    fireEvent.click(all());
    expect(screen.getByRole("heading", { name: "4 selected" })).toBeTruthy();
    act(() => {
      fireEvent.keyDown(document, { key: "Escape" });
    });
    expect(screen.getByRole("heading", { name: "Moved aside" })).toBeTruthy();
    expect(box("a").getAttribute("aria-checked")).toBe("false");
  });

  it("brings in only the rows that can be, one request at a time", async () => {
    const fake = await daemon([entry("a"), entry("b", { imported_as: "b" }), entry("c")]);

    fireEvent.click(all());
    await press("Bring in");

    expect(fake.sent.map((request) => [request.entry_id, request.action])).toEqual([
      ["a", "import"],
      ["c", "import"],
    ]);
    expect(fake.overlapped()).toBe(false);
  });

  it("offers no bulk Restore in managed mode", async () => {
    await daemon([entry("a")], [], true);

    fireEvent.click(all());
    expect(screen.queryByRole("button", { name: "Restore" })).toBeNull();
  });

  it("confirms a delete by name, and keeps what failed selected", async () => {
    const fake = await daemon([entry("a"), entry("b", { link: true })], ["b"]);

    fireEvent.click(all());
    await press("Delete");
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(/a and b/)).toBeTruthy();
    expect(within(dialog).getByText(/only the link is removed/)).toBeTruthy();
    expect(fake.sent).toEqual([]);
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    });

    expect(fake.sent).toHaveLength(2);
    expect(screen.getByRole("alert").textContent).toContain("1 deleted · 1 failed");
    expect(screen.getByRole("alert").textContent).toContain("The folder is in use.");
    expect(box("b").getAttribute("aria-checked")).toBe("true");
  });
});
