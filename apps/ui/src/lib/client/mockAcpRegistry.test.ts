import { describe, expect, it } from "vitest";
import type { AcpAgent } from "@/gen";
import { mockProviderCatalog, mockRegistryAgents, mockRegistryPlan } from "./mockAcpRegistry";

const configured = (fields: Record<string, unknown>) =>
  ({ id: "work", name: "Work", command: "dsh", env: {}, ...fields }) as unknown as AcpAgent;

const provider = (id: string, agents: AcpAgent[]) =>
  mockProviderCatalog(agents).find((entry) => entry.id === id);

describe("the demo ACP registry", () => {
  it("plans a first install as one, and only a second as an update", () => {
    // A command someone typed has no registry id, whichever way that is sent.
    const typed = [configured({}), configured({ id: "other", registry_id: null })];
    expect(mockRegistryPlan("kiro", typed)?.agent).not.toHaveProperty("installed_as");
    for (const entry of mockRegistryAgents(typed)) {
      expect(entry).not.toHaveProperty("installed_as");
    }
    expect(provider("fx", typed)?.configured).toEqual([]);

    const installed = [configured({ registry_id: "kiro" })];
    expect(mockRegistryPlan("kiro", installed)?.agent.installed_as).toBe("work");
  });

  it("signs in with the program an install put in place", () => {
    const command = "/data/acp-registry/kiro/3.14.0-ab12cd34/kiro";
    const installed = [configured({ command, registry_id: "kiro" })];
    expect(provider("kiro", installed)?.sign_in_command).toBe(`${command} login`);
    expect(provider("kiro", [])?.sign_in_command).toBe("kiro-cli login");
  });
});
