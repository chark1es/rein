import { describe, expect, it } from "vitest";
import { parseSkillsShInput } from "./skillsSh";

describe("parseSkillsShInput", () => {
  it("reads owner/repo and owner/repo@skill", () => {
    expect(parseSkillsShInput("vercel-labs/agent-skills")).toEqual({
      package: "vercel-labs/agent-skills",
      skills: [],
    });
    expect(parseSkillsShInput(" vercel-labs/agent-skills@web-design-guidelines ")).toEqual({
      package: "vercel-labs/agent-skills",
      skills: ["web-design-guidelines"],
    });
  });

  it("reads a GitHub link, including one to a single skill", () => {
    expect(parseSkillsShInput("https://github.com/vercel-labs/agent-skills")).toEqual({
      package: "https://github.com/vercel-labs/agent-skills",
      skills: [],
    });
    expect(
      parseSkillsShInput(
        "https://github.com/vercel-labs/agent-skills/tree/main/skills/web-design-guidelines",
      ),
    ).toEqual({
      package: "https://github.com/vercel-labs/agent-skills",
      skills: ["web-design-guidelines"],
    });
  });

  it("reads a command pasted from skills.sh, whatever runs it", () => {
    const expected = { package: "vercel-labs/agent-skills", skills: ["web-design-guidelines"] };
    for (const command of [
      "npx skills add vercel-labs/agent-skills --skill web-design-guidelines",
      "$ npx -y skills add vercel-labs/agent-skills -s web-design-guidelines",
      "bunx skills add vercel-labs/agent-skills --skill=web-design-guidelines",
      "pnpm dlx skills add vercel-labs/agent-skills --skill web-design-guidelines -g -y",
      "yarn dlx skills@1 add vercel-labs/agent-skills -a claude-code codex --skill web-design-guidelines",
    ]) {
      expect(parseSkillsShInput(command), command).toEqual(expected);
    }
    expect(parseSkillsShInput("npx skills add owner/repo --skill one two --agent codex")).toEqual({
      package: "owner/repo",
      skills: ["one", "two"],
    });
  });

  it("refuses anything that is not a package", () => {
    for (const input of [
      "",
      "just words here",
      "npx something-else add owner/repo",
      "rm -rf ~",
      "owner/repo; rm -rf ~",
      "owner/../repo",
      "owner/repo@-x",
      "npx skills add --list",
      "https://evil.test/$(id)",
    ]) {
      expect(parseSkillsShInput(input), input).toBeNull();
    }
  });
});
