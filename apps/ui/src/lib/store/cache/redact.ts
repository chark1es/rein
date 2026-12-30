/**
 * Takes credential-shaped text out of what is saved on the device (ADR-094).
 *
 * The rules are the ones rein's memory store uses to refuse a secret
 * (`crates/rein-memory/src/secrets.rs`): known vendor key prefixes, bearer and
 * basic authorization values, PEM private keys, JSON Web Tokens, secret
 * assignments (`PASSWORD=…`, `"api_key": "…"`), URLs with a password, and long
 * random-looking tokens. Where memory refuses the whole note, the saved copy
 * replaces just the matching value with {@link REDACTED}, so the transcript
 * still reads; the live transcript from the computer is never changed. The
 * rules err towards redacting.
 */

/** What a redacted value is replaced with. */
export const REDACTED = "[redacted]";

/** Known credential prefixes, as in `rein-memory`. */
const PREFIXES = [
  "sk-ant-",
  "sk-proj-",
  "sk-",
  "ghp_",
  "gho_",
  "ghu_",
  "ghs_",
  "ghr_",
  "github_pat_",
  "glpat-",
  "xoxb-",
  "xoxp-",
  "xoxa-",
  "xoxs-",
  "xapp-",
  "AKIA",
  "ASIA",
  "AIza",
  "lin_api_",
  "ATBB",
  "ATATT",
  "npm_",
  "pypi-",
  "hf_",
  "rein_mcp_",
  "rein_at_",
  "rein_rt_",
  "rein_tok_",
  "rk_live_",
  "sk_live_",
  "pk_live_",
  "whsec_",
];

/** A prefix needs this many token characters after it to count. */
const PREFIX_MIN_TAIL = 12;

const SECRET_NAMES = [
  "password",
  "passwd",
  "secret",
  "token",
  "api_key",
  "apikey",
  "api-key",
  "access_key",
  "private_key",
  "client_secret",
  "auth_key",
  "credential",
];

const regexEscape = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/*
 * Each pattern is matched while a person types, over text they did not choose: a
 * hash or a bundle can be one run of 100,000 characters. A part that may repeat and
 * may also begin anywhere in such a run has an upper limit, or every place in it
 * would be a start that reads to its end.
 */
const PEM = /-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)/g;
const PREFIXED = new RegExp(
  `(^|[^A-Za-z0-9])((?:${PREFIXES.map(regexEscape).join("|")})[A-Za-z0-9_-]{${PREFIX_MIN_TAIL},})`,
  "g",
);
const AUTHORIZATION = /\b(bearer|basic)\s+([A-Za-z0-9_\-./+=]{16,})/gi;
const TOKEN_HEADER = /(:\s*token\s+)([A-Za-z0-9_\-./+=]{16,})/gi;
// A header past the limit is long enough for RANDOM.
const JWT = /\beyJ[A-Za-z0-9_=-]{5,2048}\.eyJ[A-Za-z0-9_=-]{5,}\.[A-Za-z0-9_=-]{8,}/g;
// Of a longer scheme, only the end is matched. The password goes all the same.
const URL_PASSWORD = /([a-z][a-z0-9+.-]{0,30}:\/\/[^\s/?#:@]+:)([^\s/?#@]+)(@)/gi;
const ASSIGNMENT = new RegExp(
  `((?:${SECRET_NAMES.map(regexEscape).join("|")})[A-Za-z0-9_"']{0,128}\\s*[=:]\\s*["']?)([^\\s"',;\`]+)`,
  "gi",
);
const RANDOM = /[A-Za-z0-9_-]{32,}/g;

/** Values that stand for a secret instead of being one. */
function isPlaceholder(value: string): boolean {
  const lower = value.toLowerCase();
  return (
    /^[$<{%]/.test(value) ||
    /^[*xX.•]+$/.test(value) ||
    ["your", "example", "placeholder", "redacted", "changeme"].some((word) =>
      lower.includes(word),
    ) ||
    lower.startsWith("env:") ||
    lower.startsWith("secret://") ||
    lower.startsWith("op://")
  );
}

function looksLikeSecretValue(value: string): boolean {
  if (value.length < 8 || isPlaceholder(value)) return false;
  const digit = /\d/.test(value);
  const upper = /[A-Z]/.test(value);
  const lower = /[a-z]/.test(value);
  const symbol = /[^A-Za-z0-9_.-]/.test(value);
  return digit || symbol || (upper && lower);
}

function entropy(value: string): number {
  const counts = new Map<string, number>();
  for (const char of value) counts.set(char, (counts.get(char) ?? 0) + 1);
  let total = 0;
  for (const count of counts.values()) {
    const p = count / value.length;
    total -= p * Math.log2(p);
  }
  return total;
}

/** A long run of mixed-case letters and digits with high entropy; hex hashes are left alone. */
function isRandom(word: string): boolean {
  return /[A-Z]/.test(word) && /[a-z]/.test(word) && /\d/.test(word) && entropy(word) >= 4.0;
}

/** `text` with every credential-shaped value replaced by {@link REDACTED}. */
export function redactSecrets(text: string): string {
  if (!text) return text;
  return text
    .replace(PEM, REDACTED)
    .replace(URL_PASSWORD, (_match, head: string, password: string, at: string) =>
      isPlaceholder(password) ? `${head}${password}${at}` : `${head}${REDACTED}${at}`,
    )
    .replace(AUTHORIZATION, (match, scheme: string, value: string) =>
      /\d/.test(value) && !isPlaceholder(value) ? `${scheme} ${REDACTED}` : match,
    )
    .replace(TOKEN_HEADER, (match, head: string, value: string) =>
      /\d/.test(value) && !isPlaceholder(value) ? `${head}${REDACTED}` : match,
    )
    .replace(PREFIXED, (_match, before: string) => `${before}${REDACTED}`)
    .replace(JWT, REDACTED)
    .replace(ASSIGNMENT, (match, head: string, value: string) =>
      looksLikeSecretValue(value) ? `${head}${REDACTED}` : match,
    )
    .replace(RANDOM, (word) => (isRandom(word) ? REDACTED : word));
}

/** The first line of a private key, in every format tools write; its end may be missing. */
const KEY_HEADER = /-----BEGIN [A-Z0-9 ]*PRIVATE KEY|PuTTY-User-Key-File-|AGE-SECRET-KEY-1/;

/** Code around a value, as in `token = readToken(...)`, rather than the value itself. */
const CODE = /[(){}[\]<>.]/;

/**
 * Whether `text` holds something shaped like a credential, by the rules above.
 * For text that must be kept as it is or not at all (`secretWork.ts`). An
 * assignment counts only with a value written out, or code could not be kept.
 */
export function holdsSecret(text: string): boolean {
  const has = (pattern: RegExp, isReal: (match: RegExpMatchArray) => boolean = () => true) => {
    for (const match of text.matchAll(pattern)) if (isReal(match)) return true;
    return false;
  };
  const isValue = ([, , value = ""]: RegExpMatchArray) => /\d/.test(value) && !isPlaceholder(value);
  return (
    KEY_HEADER.test(text) ||
    has(PREFIXED) ||
    has(JWT) ||
    has(URL_PASSWORD, ([, , password = ""]) => !isPlaceholder(password)) ||
    has(AUTHORIZATION, isValue) ||
    has(TOKEN_HEADER, isValue) ||
    has(ASSIGNMENT, ([, head = "", value = ""]) =>
      /["']$/.test(head)
        ? looksLikeSecretValue(value)
        : /\d/.test(value) && !CODE.test(value) && looksLikeSecretValue(value),
    ) ||
    has(RANDOM, ([word]) => isRandom(word))
  );
}
