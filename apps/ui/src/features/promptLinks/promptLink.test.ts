import { describe, expect, it } from "vitest";

import { isPromptLink, MAX_PROMPT, readPromptLink, repoName, writePromptLink } from "./promptLink";

function link(raw: string) {
  const reading = readPromptLink(raw);
  if (!reading?.ok) throw new Error(`not read: ${JSON.stringify(reading)}`);
  return reading.link;
}

describe("reading a prompt link", () => {
  it("reads the prompt, repository, harness and model", () => {
    expect(
      link(
        "rein://new-thread?prompt=Fix%20it%0A%2Bnow&repo=acme%2Fapi&harness=claude-code&model=opus-5",
      ),
    ).toEqual({
      prompt: "Fix it\n+now",
      repo: "acme/api",
      harness: "claude_code",
      model: "opus-5",
      cleaned: false,
    });
    expect(link("#new-thread?prompt=What%3F%20Why%3F")).toMatchObject({
      prompt: "What? Why?",
      repo: null,
      harness: null,
      model: null,
    });
  });

  it("leaves every other link to its own handler", () => {
    for (const raw of [
      "rein://pair?e=1&d=2&p=3",
      "rein://connect?daemon=ws%3A%2F%2Fx&token=t",
      "rein://callback?code=c&state=s",
      "rein://thread/th_1",
      "https://example.test/#new-thread?prompt=x",
      "#other?prompt=x",
      "#",
      "",
      "not a url",
    ]) {
      expect(readPromptLink(raw), raw).toBeNull();
      expect(isPromptLink(raw), raw).toBe(false);
    }
  });

  it("refuses a link it would have to guess at", () => {
    const damaged = { ok: false, problem: "damaged" };
    expect(readPromptLink("rein://new-thread?prompt=a&prompt=b")).toEqual(damaged);
    expect(readPromptLink("rein://new-thread?prompt=a&repo=..%2F..%2Fetc")).toEqual(damaged);
    expect(readPromptLink("rein://new-thread?prompt=a&repo=%2Fhome%2Fme%2Fapi")).toEqual(damaged);
    expect(readPromptLink("rein://new-thread?prompt=a&model=two%20words")).toEqual(damaged);
    expect(readPromptLink("rein://new-thread")).toEqual({ ok: false, problem: "empty" });
    expect(readPromptLink("rein://new-thread?prompt=%20%0A")).toEqual({
      ok: false,
      problem: "empty",
    });
    expect(readPromptLink(`rein://new-thread?prompt=${"a".repeat(MAX_PROMPT + 1)}`)).toEqual({
      ok: false,
      problem: "tooLong",
    });
  });

  it("takes out what cannot be seen and says so", () => {
    const hidden = "Run\u202e tests\u200b\u{e0041}\u0007";
    expect(link(`rein://new-thread?prompt=${encodeURIComponent(hidden)}`)).toMatchObject({
      prompt: "Run tests",
      cleaned: true,
    });
    // Line breaks, tabs and joined emoji are ordinary text.
    const plain = "a\r\n\tb 👩‍💻";
    expect(link(`rein://new-thread?prompt=${encodeURIComponent(plain)}`)).toMatchObject({
      prompt: "a\n\tb 👩‍💻",
      cleaned: false,
    });
  });

  it("never lets a link name a configured agent", () => {
    expect(link("rein://new-thread?prompt=a&harness=acp").harness).toBeNull();
    expect(link("rein://new-thread?prompt=a&harness=unheard-of").harness).toBeNull();
  });
});

describe("writing a prompt link", () => {
  it("is read back as it was written", () => {
    const parts = {
      prompt: "Fix 100% of a+b & c#d\nthen “stop”",
      repo: "github.com/acme/api",
      harness: "codex" as const,
      model: "gpt-5.4-mini",
    };
    const app = writePromptLink(parts) ?? "";
    expect(app.startsWith("rein://new-thread?")).toBe(true);
    expect(app).not.toContain("+");
    expect(link(app)).toEqual({ ...parts, cleaned: false });
    const web = writePromptLink(parts, "https://relay.test/app/") ?? "";
    // After the `#`, so a browser never sends the words to the server.
    expect(web.startsWith("https://relay.test/app/#new-thread?")).toBe(true);
    expect(link(web.slice(web.indexOf("#")))).toEqual({ ...parts, cleaned: false });
  });

  it("leaves out a folder and a configured agent, and refuses an unusable prompt", () => {
    const link = writePromptLink({
      prompt: "a",
      repo: "C:\\Users\\me\\api",
      harness: "acp",
      model: "m",
    });
    expect(link).toBe("rein://new-thread?prompt=a");
    expect(writePromptLink({ prompt: "  " })).toBeNull();
    expect(writePromptLink({ prompt: "a".repeat(MAX_PROMPT + 1) })).toBeNull();
  });

  it("names a repository from its web address", () => {
    expect(repoName("https://github.com/acme/api.git")).toBe("github.com/acme/api");
    expect(repoName("acme/api/")).toBe("acme/api");
    expect(repoName("/home/me/api")).toBeNull();
    expect(repoName("a b")).toBeNull();
  });
});
