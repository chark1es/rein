/**
 * Windows-to-WSL path translation (ADR-164).
 *
 * Mirrors `apps/desktop/src-tauri/src/wsl/paths.rs` so the UI translates
 * Windows drive and WSL UNC paths handed to a WSL computer (folder picker,
 * drag and drop of files and folders) immediately, and can optionally refine
 * drive paths with `wslpath -u` via the desktop shell.
 */

export type WslUncPath = {
  distro: string;
  linuxPath: string;
};

const WSL_UNC_PREFIXES = ["\\\\wsl.localhost\\", "\\\\wsl$\\"] as const;
const WSL_DISTRO_NAME_PATTERN = /^(?!\.{1,2}$)[\w.-](?:[\w .-]*[\w.-])?$/;
const WINDOWS_DRIVE_PATTERN = /^([A-Za-z]):(?:([\\/])(.*))?$/;

/** Whether a host's `platform` string indicates a WSL distribution (`wsl:<distro>`). */
export function isWslPlatform(platform: string | null | undefined): boolean {
  return typeof platform === "string" && platform.startsWith("wsl:");
}

/** Extracts the distribution name from a `wsl:<distro>` platform string. */
export function wslDistroFromPlatform(platform: string | null | undefined): string | null {
  if (!isWslPlatform(platform) || !platform) return null;
  const distro = platform.slice("wsl:".length).trim();
  return distro.length > 0 ? distro : null;
}

/**
 * Parses `\\wsl$\<distro>\...` or `\\wsl.localhost\<distro>\...` (accepting
 * either slash direction). Preserves trailing whitespace on folder names.
 */
export function parseWslUncPath(input: string): WslUncPath | null {
  const normalized = input.trimStart().replaceAll("/", "\\");
  const lower = normalized.toLowerCase();
  const prefix = WSL_UNC_PREFIXES.find((candidate) => lower.startsWith(candidate));
  if (!prefix) return null;

  const rest = normalized.slice(prefix.length);
  const segments = rest.split("\\").filter((segment) => segment.length > 0);
  const distro = segments.shift();
  if (!distro || !WSL_DISTRO_NAME_PATTERN.test(distro)) return null;

  return {
    distro,
    linuxPath: segments.length === 0 ? "/" : `/${segments.join("/")}`,
  };
}

/**
 * Translates a Windows drive path (`C:\Users\alice\repo`, `d:/work`) into a
 * WSL mount path (`/mnt/c/Users/alice/repo`, `/mnt/d/work`).
 */
export function windowsDriveToWslPath(input: string, mountRoot = "/mnt"): string | null {
  const trimmed = input.trimStart();
  const match = WINDOWS_DRIVE_PATTERN.exec(trimmed);
  if (!match) return null;
  const drive = match[1]?.toLowerCase();
  if (!drive) return null;
  const root = mountRoot.replace(/\/+$/, "");
  const rest = (match[3] ?? "").replaceAll("\\", "/").replace(/^\/+/, "");
  return rest.length === 0 ? `${root}/${drive}` : `${root}/${drive}/${rest}`;
}

/** Whether `input` looks like a Windows drive or WSL UNC path. */
export function isWindowsPath(input: string): boolean {
  return parseWslUncPath(input) !== null || windowsDriveToWslPath(input) !== null;
}

/**
 * Pure Windows-to-WSL path translation for `targetDistro` (or any distro when
 * omitted). Already-Linux paths and UNC paths naming a different distribution
 * pass through unchanged.
 */
export function translateWindowsPathForWsl(
  input: string,
  targetDistro: string | null = null,
): string {
  const unc = parseWslUncPath(input);
  if (unc) {
    if (targetDistro === null || unc.distro.toLowerCase() === targetDistro.toLowerCase()) {
      return unc.linuxPath;
    }
    return input;
  }
  const mounted = windowsDriveToWslPath(input);
  if (mounted !== null) return mounted;
  return input;
}
