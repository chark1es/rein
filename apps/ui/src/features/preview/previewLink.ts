/** Whether a path names an HTML file that can open in the Preview tab. */
export function isHtmlPath(path: string): boolean {
  const clean = path.trim().split(/[?#]/, 1)[0] ?? "";
  return /\.html?$/i.test(clean);
}

/**
 * True when a click on a markdown `.html` link should open the preview.
 *
 * Modifier-clicks keep the browser's own behaviour (a new tab, a download),
 * so a ⌘-click never hijacks the link.
 */
export function previewLinkOpens(event: {
  metaKey?: boolean;
  ctrlKey?: boolean;
  shiftKey?: boolean;
  altKey?: boolean;
  button?: number;
}): boolean {
  if (event.button !== undefined && event.button !== 0) return false;
  return !(event.metaKey || event.ctrlKey || event.shiftKey || event.altKey);
}

/** Turns an agent's markdown link into a workspace-relative HTML path. */
export function previewPathFromLink(href: string): string | null {
  const trimmed = href.trim();
  if (!trimmed || trimmed.startsWith("#") || trimmed.startsWith("//")) return null;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) return null;
  if (!isHtmlPath(trimmed)) return null;
  const clean = cleanedLinkPath(trimmed);
  // A link is resolved from the workspace root, so it cannot climb out.
  if (!clean || clean === ".." || clean.startsWith("../") || clean.includes("/../")) return null;
  return clean;
}

function cleanedLinkPath(href: string): string {
  const withoutQuery = href.split(/[?#]/, 1)[0] ?? "";
  let decoded = withoutQuery;
  try {
    decoded = decodeURIComponent(withoutQuery);
  } catch {
    decoded = withoutQuery;
  }
  return decoded.replace(/\\/g, "/").replace(/^\.\//, "").replace(/^\/+/, "");
}
