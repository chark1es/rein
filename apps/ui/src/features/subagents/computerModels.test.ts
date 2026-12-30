import { beforeEach, describe, expect, it, vi } from "vitest";
import { ensureNamespaces } from "@/lib/i18n";

await ensureNamespaces(["thread"]);

const sent = vi.hoisted(() => [] as Array<Record<string, unknown>>);

vi.mock("@/lib/store/appStore", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/appStore")>()),
  clientFor: () => ({
    request: async (body: Record<string, unknown>) => {
      sent.push(body);
      // Each configured ACP agent has its own list.
      return {
        type: "harness_models",
        catalogs: [
          {
            harness: "acp",
            agent_id: "first",
            models: [{ id: "first-model" }],
            source: { kind: "harness" },
          },
          {
            harness: "acp",
            agent_id: "second",
            models: [{ id: "second-model" }],
            source: { kind: "harness" },
          },
        ],
      };
    },
  }),
}));

const { computerModels } = await import("./remoteSubagents");

beforeEach(() => {
  sent.length = 0;
});

describe("another computer's model list", () => {
  it("asks for the chosen ACP agent's list and answers with that agent's models", async () => {
    const second = await computerModels("machine:orion", "acp", "second");
    expect(sent.at(-1)).toMatchObject({
      type: "list_harness_models",
      harness: "acp",
      agent_id: "second",
    });
    expect(second?.models.map((model) => model.id)).toEqual(["second-model"]);
    const first = await computerModels("machine:orion", "acp", "first");
    expect(first?.models.map((model) => model.id)).toEqual(["first-model"]);
  });
});
