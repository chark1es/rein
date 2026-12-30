// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from "vitest";
import { draftStorageKey } from "../drafts";
import { ownedHost } from "../keptHost";
import { keptComputers, noteKeptComputer, ownersOf, settleKeptComputer } from "./keptComputers";
import { endRefusals, hostRefused, noteRefusal } from "./refusals";

const DAY = 24 * 60 * 60 * 1000;
const studio = { way: "local", name: "studio", hosts: ["host_studio"] };

beforeEach(() => {
  localStorage.clear();
  endRefusals(() => true);
});

describe("the computers words are kept for (ADR-323)", () => {
  it("are one computer, reached directly or through the account", () => {
    noteKeptComputer("journal:a", { ...studio, pinned: "paired:key" });
    noteKeptComputer("journal:a", { ...studio, way: "machine:m_1", pinned: "machine:m_1" });
    expect(ownersOf("paired:key")).toEqual(["journal:a"]);
    expect(ownersOf("machine:m_1")).toEqual(["journal:a"]);
    noteRefusal("machine:m_1", { name: "studio", host: "host_studio" });
    expect(hostRefused(ownedHost("host_studio", "journal:a"))).toBe(true);
    // Another one of that name accepts this device.
    expect(hostRefused(ownedHost("host_studio", "journal:b"))).toBe(false);
  });

  it("are the same by their pinned key when the journal is another one", () => {
    noteKeptComputer("machine:m_1", { ...studio, pinned: "machine:m_1" });
    expect(noteKeptComputer("journal:a", { ...studio, pinned: "machine:m_1" })).toEqual([
      "machine:m_1",
    ]);
    // Its words could not move: they are offered, and it is asked for again.
    settleKeptComputer("machine:m_1", false);
    expect(keptComputers()["machine:m_1"]?.replaced).toBe(true);
    expect(noteKeptComputer("journal:a", { ...studio, pinned: "machine:m_1" })).toEqual([
      "machine:m_1",
    ]);
    settleKeptComputer("machine:m_1", true);
    expect(Object.keys(keptComputers())).toEqual(["journal:a"]);
  });

  it("are not the same by an address, where one gave way to the other", () => {
    noteKeptComputer("journal:a", { ...studio, pinned: null });
    expect(noteKeptComputer("journal:b", { ...studio, pinned: null })).toEqual([]);
    expect(keptComputers()["journal:a"]?.replaced).toBe(true);
    // It answers there again.
    noteKeptComputer("journal:a", { ...studio, pinned: null });
    expect(keptComputers()["journal:a"]?.replaced).toBeUndefined();
  });

  it("are forgotten after a month, but not while words of theirs are here", () => {
    noteKeptComputer("journal:a", { ...studio, pinned: "machine:a" }, 0);
    noteKeptComputer("journal:b", { ...studio, pinned: "machine:b" }, 0);
    localStorage.setItem(
      draftStorageKey("new-thread", ownedHost("host_studio", "journal:b"), "~/code"),
      "{}",
    );
    noteKeptComputer("journal:c", { ...studio, pinned: "machine:c" }, 31 * DAY);
    expect(Object.keys(keptComputers()).sort()).toEqual(["journal:b", "journal:c"]);
  });
});
