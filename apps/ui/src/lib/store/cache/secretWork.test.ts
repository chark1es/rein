import { describe, expect, it } from "vitest";
import { mayHoldSecret } from "./secretWork";

/** Built when the test runs, so nothing here reads as a real secret. */
const fake = (prefix: string, length: number) =>
  prefix + "aB3dE5fG7hJ9kL2mN4pQ6rS8tU".repeat(4).slice(0, length);
const named = (path: string) => mayHoldSecret([path], []);
const saying = (text: string) => mayHoldSecret(["notes.txt"], [text]);

describe("work that may hold a secret", () => {
  it("is known by the file's name", () => {
    for (const path of [
      ".env",
      "app/.env.production",
      "deploy/prod.env",
      ".git-credentials",
      ".netrc",
      ".npmrc",
      "certs/server.pem",
      "keys/deploy_id.key",
      "home/.ssh/work",
      ".aws/config",
      "id_ed25519_work",
      "gcp-service-account.json",
      "config/credentials.yml",
      "config/secrets.toml",
      "infra/prod.tfvars",
    ]) {
      expect(named(path), path).toBe(true);
    }
  });

  it("is not every file whose code is about secrets", () => {
    for (const path of [
      "src/secrets.ts",
      "docs/secrets.md",
      "src/env.ts",
      "src/keys.rs",
      "a.json",
    ]) {
      expect(named(path), path).toBe(false);
    }
  });

  it("is known by the name from before a rename", () => {
    expect(mayHoldSecret(["notes.txt", "id_rsa"], [])).toBe(true);
    expect(mayHoldSecret(["notes.txt", null, undefined], [null, undefined, ""])).toBe(false);
  });

  it("is known by what it says, whatever its name", () => {
    for (const kind of ["RSA ", "OPENSSH ", "ENCRYPTED ", ""]) {
      expect(saying(`-----BEGIN ${kind}PRIVATE KEY-----\nMIIE`), kind).toBe(true);
    }
    expect(saying(`-----BEGIN PGP ${"PRIVATE"} KEY BLOCK-----`)).toBe(true);
    expect(saying(`PuTTY-User-Key-${"File"}-3: ssh-ed25519`)).toBe(true);
    expect(saying(`const key = "${fake("sk-ant-", 24)}";`)).toBe(true);
    expect(saying(fake("ghp_", 36))).toBe(true);
    expect(saying(`${fake("eyJ", 20)}.${fake("eyJ", 30)}.${fake("", 20)}`)).toBe(true);
    expect(saying(`https://me:${fake("p4", 10)}@example.com/repo.git`)).toBe(true);
    expect(saying(`password: ${fake("Pw", 10)}`)).toBe(true);
    expect(saying(`const secret = "${fake("x9", 12)}";`)).toBe(true);
  });

  it("is not ordinary code that names one", () => {
    for (const text of [
      "const token = readToken(request.headers);",
      "password: string;",
      "let apiKey: Option<String> = None;",
      "token = session.token",
      "if (secret === null) return;",
      "const password = process.env.PASSWORD;",
      "Root commit 3f9a1c0e7d2b4a6f8e1c3b5d7f9a1c0e7d2b4a6f",
    ]) {
      expect(saying(text), text).toBe(false);
    }
  });
});
