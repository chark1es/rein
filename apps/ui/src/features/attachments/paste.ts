/** Whether the HTML beside a pasted picture is only that picture (a browser's Copy Image). */
function htmlIsOnlyImage(html: string): boolean {
  if (!html) return false;
  const body = new DOMParser().parseFromString(html, "text/html").body;
  return body.querySelector("img") !== null && !(body.textContent ?? "").trim();
}

/**
 * Whether a paste attaches its files, or gives its text to the box. Word,
 * Excel and Pages put a rendered picture beside the copied text, so files
 * alone do not mean the person copied a file.
 */
export function pasteAttachesFiles(paste: {
  files: readonly File[];
  text: string;
  html: string;
}): boolean {
  if (paste.files.length === 0) return false;
  if (!paste.text.trim()) return true;
  if (paste.files.some((file) => !file.type.startsWith("image/"))) return true;
  // A file manager puts the copied files' names beside them.
  const names = new Set(paste.files.map((file) => file.name));
  const lines = paste.text.split(/\r?\n/).filter((line) => line.trim());
  if (lines.every((line) => names.has(line.trim()))) return true;
  // Copy Image puts the picture's address beside it.
  return htmlIsOnlyImage(paste.html);
}
