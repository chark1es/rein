function parsed(html: string): HTMLElement {
  return new DOMParser().parseFromString(html, "text/html").body;
}

/** Whether the HTML beside a pasted picture is only that picture (a browser's Copy Image). */
function htmlIsOnlyImage(html: string): boolean {
  if (!html) return false;
  const body = parsed(html);
  return body.querySelector("img") !== null && !(body.textContent ?? "").trim();
}

/**
 * The pictures to attach beside pasted text: a chat message copied with its
 * picture has both, and its HTML shows them together. Office apps name their
 * pictures by a file on that computer, and put one drawing of everything on
 * the clipboard: that one is the text again. For a paste that does not attach
 * its files anyway (`pasteAttachesFiles`).
 */
export function imagesBesideText(paste: { files: readonly File[]; html: string }): File[] {
  if (paste.files.length === 0 || !paste.html) return [];
  const body = parsed(paste.html);
  const shown = [...body.querySelectorAll("img")].filter(
    (image) => !/^file:/i.test(image.getAttribute("src") ?? "file:"),
  );
  if (shown.length === 0 || !(body.textContent ?? "").trim()) return [];
  return paste.files.filter((file) => file.type.startsWith("image/")).slice(0, shown.length);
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
