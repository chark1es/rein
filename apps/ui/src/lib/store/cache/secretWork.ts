import { holdsSecret } from "./redact";

/**
 * Whether work from the IDE may hold a secret, and so is never written to this
 * device (ADR-309): the one rule for file edits, quoted lines and comments.
 *
 * Saved threads take the secret out and keep the rest (`redact.ts`). An edit
 * cannot be treated so, since the text that comes back is saved over the real
 * file. In doubt nothing is kept: the person is asked before leaving instead.
 */

/** Files that exist to hold one: environment files, credential stores, keys. */
const SECRET_FILE =
  /^(\.env.*|.+\.env|_?\.?netrc|\.npmrc|\.yarnrc.*|\.pypirc|\.pgpass|\.my\.cnf|\.htpasswd|\.git-credentials|\.vault-token|\.dockercfg|\.?kubeconfig|id_(rsa|dsa|ecdsa|ed25519).*|.+\.(pem|key|der|p8|p12|pfx|pkcs12|jks|keystore|ppk|pgp|gpg|asc|kdbx?|ovpn|tfvars|tfstate|kubeconfig))$/i;
/** Folders of nothing but settings that hold them. */
const SECRET_FOLDER = /(^|\/)\.(ssh|gnupg|aws|azure|kube|docker)\//i;
/** Names that say so, unless the file is code or prose about it (`secrets.ts`). */
const SECRET_WORD =
  /credential|secret|passw(or)?d|htpasswd|private[-_.]?key|(api|access)[-_.]?key|auth[-_.]?token|service[-_.]?account/i;
const CODE_OR_PROSE =
  /\.(c|cc|cpp|cs|css|dart|go|h|hpp|html?|java|jsx?|kt|kts|lua|mdx?|[cm]js|php|py|rb|rs|scala|scss|sql|svelte|swift|[cm]?tsx?|txt|vue)$/i;

function isSecretFile(path: string): boolean {
  const name = path.split(/[/\\]/).at(-1) ?? path;
  return (
    SECRET_FILE.test(name) ||
    SECRET_FOLDER.test(path.replaceAll("\\", "/")) ||
    (SECRET_WORD.test(name) && !CODE_OR_PROSE.test(name))
  );
}

/** `names` are all a file is known by, the one from before a rename too. */
export function mayHoldSecret(
  names: readonly (string | null | undefined)[],
  texts: readonly (string | null | undefined)[],
): boolean {
  return (
    names.some((name) => !!name && isSecretFile(name)) ||
    texts.some((text) => !!text && holdsSecret(text))
  );
}
