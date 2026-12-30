import { expect, it, vi } from "vitest";

import { deliverWorkspaceUpdate, nextListingId, onWorkspaceUpdate } from "./workspaceUpdates";

it("isolates computers and folders, ignores malformed badges and releases listeners", () => {
  const client = {};
  const read = vi.fn();
  const stop = onWorkspaceUpdate(client, "/work", read);
  const update = {
    kind: "folder_badges" as const,
    path: "",
    workspace: "/work",
    listing_id: nextListingId(),
    badges: [],
  };
  expect(nextListingId()).not.toBe(update.listing_id);
  deliverWorkspaceUpdate({}, update);
  deliverWorkspaceUpdate(client, { ...update, workspace: "/other" });
  deliverWorkspaceUpdate(client, { ...update, badges: [["x", "bad" as never]] });
  expect(read).not.toHaveBeenCalled();
  deliverWorkspaceUpdate(client, update);
  deliverWorkspaceUpdate(client, { kind: "git_status_changed", workspace: "/work" });
  stop();
  deliverWorkspaceUpdate(client, update);
  expect(read).toHaveBeenCalledTimes(2);
});
