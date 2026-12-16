// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type { HarnessKind, SkillDuplicate, SkillInventory, SkillPlace, SkillSummary } from "@/gen";
import { protoError, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { expectSkeletonLoad } from "@/test/loading";
import { installPopupStubs } from "@/test/popups";
import { lastToast } from "@/test/toasts";
import { SkillsPage } from "./SkillsPage";
import { resetSkillsStore, setSkillsRequesterForTests } from "./store";

await ensureNamespaces(["dialogs", "library"]);

let phone = false;

beforeAll(() => {
  installPopupStubs();
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: phone && query === "(max-width: 639px)",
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
  phone = false;
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  cleanup();
  setSkillsRequesterForTests(null);
});

describe("the Skills page while the registry is read", () => {
  it("draws the summary and the list as placeholders, with no words", async () => {
    // Nothing answers: the first read stays out.
    setSkillsRequesterForTests(() => new Promise<never>(() => undefined));
    await act(async () => {
      render(<SkillsPage />);
    });
    const main = screen.getByRole("main", { name: "Skills" });
    await expectSkeletonLoad("Loading skills", main);
    // The summary under the heading is a bar that waits like the list does.
    const summary = main.querySelector("h1 + .q-muted .q-skel-wait");
    expect(summary?.querySelector("[data-slot='skeleton']")).not.toBeNull();
    // A fixed height equal to the summary's 18 px line, not the `lh` unit.
    expect(summary?.className).toContain("h-4.5");
    expect(summary?.className).not.toMatch(/lh/);
  });
});

// ---------------------------------------------------------------------------
// One switch per skill (ADR-130)
// ---------------------------------------------------------------------------

function npxSkill(enabled: boolean): SkillSummary {
  const from = (harness: HarnessKind): SkillPlace => ({
    path:
      harness === "claude_code"
        ? "/home/atlas/.claude/skills/unslop"
        : "/home/atlas/.agents/skills/unslop",
    kind: harness === "claude_code" ? "link" : "shared",
    owner: "skills_sh",
    version: "4e572d0",
    modified_at: null,
    harnesses: [harness],
  });
  return {
    id: "sk_unslop",
    name: "unslop",
    description: "Make prose plain.",
    version: "4e572d0",
    source: { type: "skills_sh", package: "owner/repo", skill: "unslop", skill_path: null },
    total_bytes: 2048,
    updated_at: "2026-12-09T10:00:00.000Z",
    installs: (["claude_code", "codex"] as HarnessKind[]).map((harness) => ({
      harness,
      installed: enabled,
      managed: false,
      enabled,
      version: enabled ? "4e572d0" : null,
      path: enabled ? from(harness).path : null,
      from: enabled ? from(harness) : null,
      seen: enabled ? 1 : 0,
      copy_fallback: false,
    })),
    conflicts: 0,
    skills_sh: "owner/repo",
  };
}

function page(skills: SkillSummary[], duplicates: SkillDuplicate[] = []): SkillInventory {
  return {
    skills,
    harnesses: (["claude_code", "codex"] as HarnessKind[]).map((harness) => ({
      harness,
      detected: true,
      user_root: `/home/atlas/.${harness === "codex" ? "codex" : "claude"}/skills`,
      project_root: null,
      also_reads: [],
      reads: [`/home/atlas/.${harness === "codex" ? "codex" : "claude"}/skills`],
    })),
    sync: {
      state: "synced",
      last_sync: new Date().toISOString(),
      pushed: 0,
      pulled: 0,
      conflicts: 0,
      etag: null,
      message: null,
      hint: null,
    },
    managed: false,
    managed_labs: false,
    disabled: [],
    shared_root: "/home/atlas/.agents/skills",
    links: true,
    duplicates,
    twins: [],
  };
}

describe("the Skills list", () => {
  it("turns a skill installed with npx skills off and on again with one switch", async () => {
    const sent: unknown[] = [];
    let on = true;
    setSkillsRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "skills_list") {
        return Promise.resolve({ type: "skills", inventory: page([npxSkill(on)]) });
      }
      if (request.type === "skills_set_on") {
        on = request.on;
        return Promise.resolve({ type: "skill_added", skill: npxSkill(on) });
      }
      return Promise.resolve({ type: "skill_conflicts", conflicts: [] });
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const main = screen.getByRole("main", { name: "Skills" });
    expect(main.textContent).toContain("1 skill · for Claude Code and Codex");
    expect(main.textContent).toContain("skills.sh · owner/repo");
    expect(main.textContent).toContain("Synced");
    // Sync runs by itself: no button for it.
    expect(screen.queryByRole("button", { name: /Sync now/ })).toBeNull();
    // No per-harness menu on the row.
    expect(screen.queryByRole("button", { name: /Harnesses for/ })).toBeNull();

    const toggle = screen.getByRole("switch", { name: "unslop on this computer" });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    await act(async () => {
      fireEvent.click(toggle);
    });
    expect(sent).toContainEqual({
      type: "skills_set_on",
      host: "atlas",
      skill_id: "sk_unslop",
      on: false,
    });
    expect(
      screen.getByRole("switch", { name: "unslop on this computer" }).getAttribute("aria-checked"),
    ).toBe("false");
    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "unslop on this computer" }));
    });
    expect(
      sent.filter((request) => (request as { type: string }).type === "skills_set_on"),
    ).toHaveLength(2);
    expect(
      screen.getByRole("switch", { name: "unslop on this computer" }).getAttribute("aria-checked"),
    ).toBe("true");
  });

  it("names a duplicate and keeps the chosen folder", async () => {
    const duplicate: SkillDuplicate = {
      name: "unslop",
      skill_id: "sk_unslop",
      harnesses: ["codex"],
      same_version: false,
      places: [
        {
          path: "/home/atlas/.agents/skills/unslop",
          kind: "shared",
          owner: "skills_sh",
          version: "4e572d0",
          modified_at: null,
          harnesses: ["codex"],
        },
        {
          path: "/home/atlas/.codex/skills/unslop",
          kind: "copy",
          owner: "rein",
          version: "81cdc0a",
          modified_at: null,
          harnesses: ["codex"],
        },
      ],
    };
    const sent: unknown[] = [];
    setSkillsRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "skills_list") {
        return Promise.resolve({ type: "skills", inventory: page([npxSkill(true)], [duplicate]) });
      }
      if (request.type === "skills_resolve_duplicate") {
        return Promise.resolve({ type: "skills", inventory: page([npxSkill(true)]) });
      }
      return Promise.resolve({ type: "skill_conflicts", conflicts: [] });
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const main = screen.getByRole("main", { name: "Skills" });
    expect(main.textContent).toContain("unslop is loaded more than once by Codex");
    expect(main.textContent).toContain("~/.codex/skills/unslop");
    expect(main.textContent).toContain("copy · placed by rein · v81cdc0");
    expect(main.textContent).toContain("shared folder · npx skills · v4e572d · recommended");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Keep selected" }));
    });
    expect(sent).toContainEqual({
      type: "skills_resolve_duplicate",
      host: "atlas",
      name: "unslop",
      keep_path: "/home/atlas/.agents/skills/unslop",
    });
    expect(main.textContent).not.toContain("loaded more than once");
  });

  it("keeps the per-harness choice in the details dialog", async () => {
    const sent: unknown[] = [];
    setSkillsRequesterForTests((request) => {
      sent.push(request);
      if (request.type === "skills_list") {
        return Promise.resolve({ type: "skills", inventory: page([npxSkill(true)]) });
      }
      if (request.type === "skills_set_enabled") {
        return Promise.resolve({ type: "skill_added", skill: npxSkill(true) });
      }
      return Promise.resolve({ type: "skill_conflicts", conflicts: [] });
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    await act(async () => {
      fireEvent.click(screen.getByText("unslop"));
    });
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("Reads ~/.claude/skills/unslop (link · npx skills)");
    expect(dialog.textContent).toContain(
      "Reads ~/.agents/skills/unslop (shared folder · npx skills)",
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("checkbox", { name: "On for Claude Code" }));
    });
    expect(sent).toContainEqual({
      type: "skills_set_enabled",
      host: "atlas",
      skill_id: "sk_unslop",
      harness: "claude_code",
      enabled: false,
    });
  });

  // R1 P2-7: a switch the daemon refuses goes back where it was and says why.
  it("puts the switch back and explains when turning a skill off fails", async () => {
    setSkillsRequesterForTests((request) => {
      if (request.type === "skills_list") {
        return Promise.resolve({ type: "skills", inventory: page([npxSkill(true)]) });
      }
      if (request.type === "skills_set_on") {
        return Promise.reject(
          new ReinRequestError(
            protoError("conflict", "The folder is in use.", "Close the editor and try again."),
          ),
        );
      }
      return Promise.resolve({ type: "skill_conflicts", conflicts: [] });
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const toggle = () => screen.getByRole("switch", { name: "unslop on this computer" });
    expect(toggle().getAttribute("aria-checked")).toBe("true");
    await act(async () => {
      fireEvent.click(toggle());
    });
    expect(toggle().getAttribute("aria-checked")).toBe("true");
    expect(toggle().hasAttribute("data-disabled")).toBe(false);
    const toast = lastToast();
    expect(toast?.title).toBe("Couldn't turn unslop off.");
    expect(toast?.description).toContain("The folder is in use.");
    expect(toast?.description).toContain("The switch is back where it was.");
    expect(toast?.variant).toBe("error");
  });
});

// ---------------------------------------------------------------------------
// The status line (ADR-135)
// ---------------------------------------------------------------------------

describe("the sync status line", () => {
  function showWith(sync: Partial<NonNullable<SkillInventory["sync"]>>) {
    const inventory = page([npxSkill(true)]);
    const base = inventory.sync as NonNullable<SkillInventory["sync"]>;
    inventory.sync = { ...base, ...sync };
    setSkillsRequesterForTests((request) =>
      request.type === "skills_list"
        ? Promise.resolve({ type: "skills", inventory })
        : Promise.resolve({ type: "skill_conflicts", conflicts: [] }),
    );
  }

  it("says sync is off for the account and opens the switch in Settings", async () => {
    showWith({
      state: "off",
      message: "sync is off for this account",
      hint: "Turn on Sync skills and MCP servers in Settings → Account; skills still work here",
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const status = screen.getByRole("status");
    expect(status.textContent).toContain("Sync is off for your account.");
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Turn it on in Settings" }));
    });
    expect(getState().ui.route).toMatchObject({ surface: "settings", path: "/settings/account" });
  });

  it("names the skill a secret kept on this computer and still says the rest synced", async () => {
    showWith({
      state: "blocked",
      last_sync: new Date().toISOString(),
      message: "deploy-notes",
      hint: "Remove the secret (SKILL.md:6 looks like a GitHub token) and rotate it; skills are synced between machines",
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const status = screen.getByRole("status");
    expect(status.textContent).toContain("Synced");
    expect(status.textContent).toContain("deploy-notes stays on this computer");
    expect(status.textContent).toContain("SKILL.md:6");
  });

  it("lists every skill a secret kept here, each with what to fix", async () => {
    showWith({
      state: "blocked",
      last_sync: new Date().toISOString(),
      message: "deploy-notes, release",
      hint: "Remove the secret (SKILL.md:6 looks like a GitHub token) and rotate it",
      blocked: [
        {
          name: "deploy-notes",
          hint: "Remove the secret (SKILL.md:6 looks like a GitHub token) and rotate it",
        },
        {
          name: "release",
          hint: "Remove the secret (notes.md:2 looks like an API key) and rotate it",
        },
      ],
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    const status = screen.getByRole("status");
    expect(status.textContent).toContain("2 skills stay on this computer");
    const items = status.querySelectorAll("li");
    expect(items).toHaveLength(2);
    expect(items[0]?.textContent).toContain("deploy-notes");
    expect(items[0]?.textContent).toContain("SKILL.md:6");
    expect(items[1]?.textContent).toContain("release");
    expect(items[1]?.textContent).toContain("notes.md:2");
  });
});

describe("selecting installed skills", () => {
  const names = ["alpha", "beta", "gamma", "omega", "review", "release"];
  const checkbox = (name: string) => screen.getByRole("checkbox", { name });
  const button = (name: string) => screen.getByRole("button", { name });
  async function show(fail?: string, beforeFailure?: Promise<void>) {
    const writes: unknown[] = [];
    let rows = names.map((name) => ({
      ...npxSkill(true),
      name,
      id: `id-${name}`,
      description: "",
    }));
    setSkillsRequesterForTests(async (request) => {
      if (request.type === "skills_list") return { type: "skills", inventory: page(rows) };
      if (request.type === "skills_conflicts") return { type: "skill_conflicts", conflicts: [] };
      writes.push(request);
      if (request.type === "skills_remove" || request.type === "skills_set_on") {
        if (request.skill_id === `id-${fail}`) {
          await beforeFailure;
          throw new ReinRequestError(protoError("conflict", "Folder in use."));
        }
        const row = rows.find((skill) => skill.id === request.skill_id);
        if (!row) throw new Error("Unknown skill");
        if (request.type === "skills_remove") rows = rows.filter((skill) => skill !== row);
        else {
          row.installs = npxSkill(request.on).installs;
          return { type: "skill_added", skill: row };
        }
      }
      return { type: "ack" };
    });
    await act(async () => {
      render(<SkillsPage />);
    });
    return writes;
  }

  it("enters phone selection explicitly and uses row taps until cleared", async () => {
    phone = true;
    const writes = await show();
    expect(screen.queryByRole("checkbox")).toBeNull();
    fireEvent.click(button("Select"));
    fireEvent.click(screen.getByText("alpha"));
    expect(checkbox("Select alpha").getAttribute("aria-checked")).toBe("true");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("1 selected")).toBeTruthy();
    fireEvent.click(button("Clear selection"));
    expect(button("Select")).toBeTruthy();
    expect(screen.getByRole("switch", { name: "alpha on this computer" })).toBeTruthy();
    expect(writes).toEqual([]);
  });

  it("shows the refused switch and retries just that skill", async () => {
    const writes = await show("gamma");
    fireEvent.click(checkbox("Select alpha"));
    fireEvent.click(checkbox("Select gamma"));
    await act(async () => {
      fireEvent.click(button("Disable"));
    });
    expect(screen.getByRole("alert").textContent).toContain("1 disabled");
    expect(checkbox("Select gamma").getAttribute("aria-checked")).toBe("true");
    expect(checkbox("Select alpha").getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      fireEvent.click(button("Disable"));
    });
    expect(writes).toHaveLength(3);
    expect(writes.at(-1)).toMatchObject({ skill_id: "id-gamma", on: false });
  });

  it("restores a failed removal on its computer when the page unmounts before the reply", async () => {
    let finish!: () => void;
    const delayed = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const writes = await show("beta", delayed);
    fireEvent.click(checkbox("Select alpha"));
    fireEvent.click(checkbox("Select beta"));
    fireEvent.click(button("Delete"));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(writes).toHaveLength(2);
    cleanup();
    await act(async () => {
      finish();
    });

    await act(async () => {
      render(<SkillsPage />);
    });
    expect(screen.getByRole("alert").textContent).toContain("beta — Folder in use.");
    expect(screen.getByText("1 selected")).toBeTruthy();
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("true");
    expect(checkbox("Select gamma").getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      store.setState({ ...getState(), localHostId: "orion" });
    });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("false");
    await act(async () => {
      store.setState({ ...getState(), localHostId: "atlas" });
    });
    expect(screen.getByRole("alert").textContent).toContain("beta — Folder in use.");
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("true");
    fireEvent.click(button("Clear selection"));
    cleanup();
    await act(async () => {
      render(<SkillsPage />);
    });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("false");
  });

  it("selects a range in display order, clears on Escape and resets on computer change", async () => {
    await show();
    const all = checkbox("Select all visible skills");
    fireEvent.click(checkbox("Select omega"));
    expect(all.getAttribute("aria-checked")).toBe("mixed");
    fireEvent.click(checkbox("Select beta"), { shiftKey: true });
    expect(screen.getByText("3 selected")).toBeTruthy();
    expect(checkbox("Select gamma").getAttribute("aria-checked")).toBe("true");
    expect(checkbox("Select alpha").getAttribute("aria-checked")).toBe("false");
    expect(fireEvent.keyDown(document.body, { key: "Escape" })).toBe(false);
    expect(all.getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByText("Disable")).toBeNull();
    fireEvent.click(checkbox("Select gamma"));
    fireEvent.click(all);
    expect(screen.getByText("6 selected")).toBeTruthy();
    await act(async () => {
      store.setState({ ...getState(), localHostId: "orion" });
    });
    expect(checkbox("Select all visible skills").getAttribute("aria-checked")).toBe("false");
    expect(screen.queryByText("Disable")).toBeNull();
  });

  it.each([
    ["Enable", true],
    ["Disable", false],
  ] as const)("applies %s only to filtered rows", async (label, on) => {
    const writes = await show();
    fireEvent.click(checkbox("Select alpha"));
    fireEvent.change(screen.getByRole("searchbox", { name: "Filter skills" }), {
      target: { value: "RE" },
    });
    expect(screen.queryByText("Enable")).toBeNull();
    const all = checkbox("Select all visible skills");
    fireEvent.click(all);
    expect(all.getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText("2 selected")).toBeTruthy();
    fireEvent.click(all);
    expect(checkbox("Select review").getAttribute("aria-checked")).toBe("false");
    fireEvent.click(all);
    await act(async () => {
      fireEvent.click(button(label));
    });
    expect(writes).toEqual(
      ["review", "release"].map((name) => ({
        type: "skills_set_on",
        host: "atlas",
        skill_id: `id-${name}`,
        on,
      })),
    );
    expect(screen.queryByText("Clear selection")).toBeNull();
  });

  it("confirms a bounded list by name, leaves cancellation alone and keeps only failed rows selected", async () => {
    const writes = await show("beta");
    fireEvent.click(checkbox("Select all visible skills"));
    fireEvent.click(button("Delete"));
    const confirm = await screen.findByRole("alertdialog");
    expect(confirm.textContent).toContain("Delete 6 skills?");
    expect(confirm.textContent).toContain("alpha");
    expect(confirm.textContent).toContain("1 more");
    expect(confirm.textContent).not.toContain("release");
    fireEvent.click(button("Cancel"));
    expect(writes).toHaveLength(0);
    fireEvent.click(button("Delete"));
    const dialog = await screen.findByRole("alertdialog");
    await act(async () => {
      fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    });
    expect(writes).toEqual(
      names.map((name) => ({ type: "skills_remove", host: "atlas", skill_id: `id-${name}` })),
    );
    expect(screen.getByText("1 selected")).toBeTruthy();
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("true");
    const report = screen.getByRole("alert");
    expect(report.textContent).toContain("5 deleted");
    expect(report.textContent).toContain("1 failed");
    expect(report.textContent).toContain("beta — Folder in use.");
    fireEvent.click(button("Clear selection"));
    expect(checkbox("Select beta").getAttribute("aria-checked")).toBe("false");
  });
});
