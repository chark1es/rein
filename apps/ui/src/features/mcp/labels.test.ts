import { afterEach, describe, expect, it } from "vitest";

import type { McpServerView } from "@/gen";
import { ensureNamespaces, setLocalePreference } from "@/lib/i18n";
import { serverStatus } from "./labels";

await ensureNamespaces(["library"]);

function remote(patch: Partial<McpServerView> = {}): McpServerView {
  return {
    id: "remote:fixture",
    name: "fixture",
    transport: { type: "http", url: "rein-remote://host_owner/fixture", header_keys: [] },
    tags: [],
    enabled: { by_harness: [], by_machine: [] },
    status: "stopped",
    tool_count: 0,
    last_error: null,
    runs_on: "host_owner",
    shared_to: [],
    imported_from: null,
    updated_at: "2026-11-13T10:00:00.000Z",
    apps_enabled: true,
    ...patch,
  };
}

describe("serverStatus for a server shared from another machine", () => {
  it("names the owning machine", () => {
    expect(serverStatus(remote(), "Office Mac")).toEqual({
      kind: "sharedFrom",
      label: "Shared from Office Mac",
      tone: "off",
    });
  });

  it("keeps an unknown owner’s id out of the label", () => {
    expect(serverStatus(remote()).label).toBe("Remote");
  });

  it("reports an unreachable owner as an error", () => {
    expect(serverStatus(remote({ status: "error" })).label).toBe("Unreachable");
  });
});

describe("serverStatus in another language", () => {
  afterEach(() => setLocalePreference("en"));

  it("keeps the kind the Sidebar picks its glyph from while the label is translated", async () => {
    await setLocalePreference("ja");
    const status = serverStatus(
      remote({ runs_on: null, status: "error", last_error: "GITHUB_TOKEN is not set" }),
    );
    expect(status).toEqual({ kind: "needsCredential", label: "認証情報が必要", tone: "warn" });
    expect(serverStatus(remote(), "Office Mac").label).toBe("Office Mac から共有");
  });
});
