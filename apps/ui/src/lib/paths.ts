/**
 * Whether two folder strings name the same folder, ignoring a trailing
 * separator. A Windows path (a drive letter or a `\\server` share) compares
 * without case and with either slash, as Windows does; every other path
 * compares exactly. The daemon's `same_folder` (threads/extras.rs) follows
 * the same rule, so the UI never offers a folder the daemon calls the same.
 */
export function sameFolder(left: string, right: string): boolean {
  return folderKey(left) === folderKey(right);
}

function folderKey(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  return /^[A-Za-z]:|^\\\\/.test(trimmed) ? trimmed.replace(/\//g, "\\").toLowerCase() : trimmed;
}
