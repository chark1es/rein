import { describe, expect, it } from "vitest";

import { holdsSecret, REDACTED, redactSecrets } from "./redact";

/**
 * The same cases `rein-memory` refuses (crates/rein-memory/src/secrets.rs),
 * redacted in place instead. Credential-shaped fixtures are built at runtime
 * so the source never holds one literally.
 */
function fake(prefix: string, tail: number): string {
  const alphabet = "aB3dE5fG7hJ9kL2mN4pQ6rS8tU0vW1xYz";
  let out = prefix;
  for (let index = 0; index < tail; index += 1) out += alphabet[index % alphabet.length];
  return out;
}

describe("redactSecrets", () => {
  it("redacts vendor keys, standing alone or inside JSON", () => {
    for (const prefix of [
      "sk-ant-",
      "ghp_",
      "github_pat_",
      "glpat-",
      "xoxb-",
      "AKIA",
      "rein_mcp_",
    ]) {
      const key = fake(prefix, 24);
      const text = redactSecrets(`Use ${key} for deploys`);
      expect(text, prefix).toBe(`Use ${REDACTED} for deploys`);
    }
    const key = fake("sk-", 30);
    expect(redactSecrets(`{"key":"${key}"}`)).not.toContain(key);
  });

  it("leaves a sentence that only names a prefix", () => {
    const prose = "GitHub tokens start with ghp_ and are rotated monthly";
    expect(redactSecrets(prose)).toBe(prose);
    const hyphens = "The risk-taking task-runner has a sk- prefix check";
    expect(redactSecrets(hyphens)).toBe(hyphens);
  });

  it("redacts authorization values but not the word", () => {
    const value = fake("t0k", 20);
    expect(redactSecrets(`send Bearer ${value}`)).toBe(`send Bearer ${REDACTED}`);
    const header = redactSecrets(`curl -H 'Authorization: Bearer ${fake("", 32)}'`);
    expect(header).not.toContain(fake("", 32));
    const prose = "The API expects a Bearer token in the header";
    expect(redactSecrets(prose)).toBe(prose);
  });

  it("redacts private keys and JSON Web Tokens", () => {
    const pem = `-----BEGIN ${"RSA"} PRIVATE KEY-----\nMIIE\n-----END ${"RSA"} PRIVATE KEY-----`;
    expect(redactSecrets(`key:\n${pem}\ndone`)).toBe(`key:\n${REDACTED}\ndone`);
    const jwt = `${fake("eyJ", 20)}.${fake("eyJ", 30)}.${fake("", 20)}`;
    expect(redactSecrets(`token is ${jwt}`)).not.toContain(jwt);
  });

  it("redacts secret assignments and keeps placeholders", () => {
    const password = fake("Pw", 10);
    expect(redactSecrets(`export DB_PASSWORD=${password}`)).toBe(`export DB_PASSWORD=${REDACTED}`);
    const secret = fake("x9", 12);
    expect(redactSecrets(`client_secret: "${secret}"`)).not.toContain(secret);
    for (const text of [
      "Run tests with TOKEN=$GITHUB_TOKEN set",
      "password: <your password here>",
      "The token: string field is optional",
      // A shell expansion, built from parts so it is not read as a template.
      ["api_key=", "$", "{API_KEY}"].join(""),
    ]) {
      expect(redactSecrets(text), text).toBe(text);
    }
  });

  it("redacts a URL's password and keeps the rest of it", () => {
    const password = fake("p4", 10);
    expect(redactSecrets(`postgres://app:${password}@db.internal/app`)).toBe(
      `postgres://app:${REDACTED}@db.internal/app`,
    );
    expect(redactSecrets("https://github.com/acme/widgets")).toBe(
      "https://github.com/acme/widgets",
    );
  });

  it("leaves hashes, ids, paths and ordinary prose alone", () => {
    for (const text of [
      "Root commit 3f9a1c0e7d2b4a6f8e1c3b5d7f9a1c0e7d2b4a6f",
      "Use `cargo test -p rein-memory` before pushing; prefer small PRs.",
      "crates/rein-daemon/src/memory/service.rs holds it",
      "thread 550e8400-e29b-41d4-a716-446655440000 finished",
    ]) {
      expect(redactSecrets(text), text).toBe(text);
    }
  });

  it("redacts a long random-looking token", () => {
    const token = fake("Q", 40);
    expect(redactSecrets(`value ${token}`)).toBe(`value ${REDACTED}`);
  });
});

describe("one long run of characters", () => {
  // Each of these took the square of its length: 20 s to several minutes here, and
  // a fraction of a second now. The limit is far from both.
  it.each([
    ["a hash", "0123456789abcdef"],
    ["schemes", "a+"],
    ["names of secrets", "token"],
    ["the beginnings of tokens", "eyJ-"],
  ])("of %s is looked through in one pass", { timeout: 5_000 }, (_name, part) => {
    const run = part.repeat(200_000 / part.length);
    expect(holdsSecret(run)).toBe(false);
    expect(redactSecrets(run)).toBe(run);
  });

  it("still finds what stands beside or inside a longer one", () => {
    const password = fake("p4", 10);
    const hash = "0123456789abcdef".repeat(100);
    expect(redactSecrets(`${hash} postgres://app:${password}@db`)).not.toContain(password);
    expect(redactSecrets(`${"x".repeat(80)}://app:${password}@db`)).not.toContain(password);
    expect(redactSecrets(`${hash}password${"_x".repeat(40)}=${password}`)).not.toContain(password);
    const claims = `${fake("eyJ", 3_000)}.${fake("eyJ", 30)}.${fake("", 20)}`;
    expect(holdsSecret(claims)).toBe(true);
    expect(redactSecrets(claims)).not.toContain(fake("eyJ", 3_000));
  });
});
