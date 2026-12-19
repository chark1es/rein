import { describe, expect, it } from "vitest";
import type { Event } from "@/gen";
import { workspaceChanges } from "./fsChanges";

const at = "2026-12-19T00:00:00Z";

describe("workspaceChanges", () => {
  it("reads a batch for its workspace", () => {
    const event = {
      type: "fs_changed_batch",
      workspace: "/work",
      changes: [{ path: "a.ts", change: "modified" }],
      rescan: true,
      at,
    } as Event;
    expect(workspaceChanges(event, "/work")).toEqual({
      changes: [{ path: "a.ts", change: "modified" }],
      rescan: true,
    });
    expect(workspaceChanges(event, "/other")).toBeNull();
  });

  it("reads an older daemon's single change", () => {
    const event = {
      type: "fs_changed",
      workspace: "/work",
      path: "b.ts",
      change: "deleted",
      at,
    } as Event;
    expect(workspaceChanges(event, "/work")).toEqual({
      changes: [{ path: "b.ts", change: "deleted" }],
      rescan: false,
    });
  });

  it("ignores other events", () => {
    const event = { type: "hosts_changed", hosts: [] } as unknown as Event;
    expect(workspaceChanges(event, "/work")).toBeNull();
  });
});
