import { describe, expect, it } from "vitest";

import type { SidebarProject } from "@/features/projects/store";
import { projectFor, repoFit } from "./match";

type Fixture = Pick<SidebarProject, "key" | "name" | "chat" | "members">;

function project(name: string, path: string, repo?: string): Fixture {
  return {
    key: path,
    name,
    members: [
      {
        machine: "local",
        host: "h",
        ownHost: "h",
        path,
        lastActivity: 0,
        project: {
          id: path,
          host: "h",
          path,
          name,
          created_at: "2026-01-01T00:00:00Z",
          git: true,
          ...(repo ? { repo } : {}),
        },
      },
    ],
  };
}

describe("a prompt link's repository among the person's projects", () => {
  const acme = project("Backend", "/code/api", "github.com/Acme/api");
  const other = project("api", "/work/api", "github.com/other/api");
  const local = project("notes", "/code/notes");

  it("prefers the checkout of that very repository", () => {
    expect(projectFor([other, acme, local], "acme/api")).toBe(acme);
    expect(projectFor([other, acme], "github.com/acme/api")).toBe(acme);
  });

  it("never takes another owner's repository of the same name", () => {
    expect(repoFit(other, "acme/api")).toBe(0);
    expect(projectFor([other, local], "acme/api")).toBeNull();
    // Only whole parts count.
    expect(repoFit(project("x", "/x", "github.com/bigacme/api"), "acme/api")).toBe(0);
  });

  it("falls back to the name, and leaves a tie to the person", () => {
    expect(projectFor([acme, local], "notes")).toBe(local);
    expect(projectFor([local], "me/notes")).toBe(local);
    expect(projectFor([acme, other], "api")).toBeNull();
    expect(projectFor([acme], "missing")).toBeNull();
  });
});
