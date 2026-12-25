/**
 * Local paths in an agent's Markdown (ADR-128).
 *
 * Agents write `![shot](/tmp/shot.png)` to show an image and
 * `[http.ts:42](/repo/src/http.ts:42)` to cite a file, as T3 Code asks of its
 * agents. This module only reads the text: whether a path exists, and what is
 * in it, is answered by the daemon of the thread's host, which is usually not
 * the machine this view runs on.
 */
import { defaultUrlTransform } from "react-markdown";

/** A local file a Markdown destination names. */
export type LocalRef = {
  /** The path as the daemon's host spells it, without the position. */
  path: string;
  /** Absolute as written (`/…`, `C:\…`, `file://`), not joined to the workspace. */
  absolute: boolean;
  line?: number;
  column?: number;
};

const SCHEME = /^([A-Za-z][A-Za-z0-9+.-]*):/;
const DRIVE = /^[A-Za-z]:[\\/]/;
/**
 * A drive as it reaches the view: micromark percent-encodes a destination, so
 * `C:\a.png` arrives as `C:%5Ca.png`.
 */
const ENCODED_DRIVE = /^[A-Za-z]:(?:[\\/]|%5C|%2F)/i;
/** `:42`, `:42:7` or `:42-50` at the end of a path. */
const POSITION_SUFFIX = /:(\d+)(?::(\d+)|-(\d+))?$/;
/** `#L42`, `#L42C7`, `#L42-L50` or `#L42-50`. */
const POSITION_HASH = /^#L(\d+)(?:C(\d+)|-L?(\d+))?$/i;
/**
 * The last label of a bare `example.com`: a link without a slash whose
 * "extension" is one of these is a web address the agent forgot the scheme of.
 */
const WEB_SUFFIXES = new Set([
  "com",
  "org",
  "net",
  "io",
  "dev",
  "app",
  "ai",
  "co",
  "me",
  "sh",
  "gg",
  "edu",
  "gov",
]);

export function isWindowsDrivePath(path: string): boolean {
  return DRIVE.test(path);
}

function hasScheme(value: string): boolean {
  if (DRIVE.test(value)) return false;
  const match = SCHEME.exec(value);
  if (!match) return false;
  // `a.ts:42` is a path with a line, not a scheme.
  return !/^\d/.test(value.slice(match[0].length));
}

function safeDecode(value: string): string {
  if (!value.includes("%")) return value;
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

function positive(value: string | undefined): number | undefined {
  if (value === undefined) return undefined;
  const number = Number.parseInt(value, 10);
  return number > 0 ? number : undefined;
}

/** Whether a relative link reads as a file rather than a page or a site. */
function looksLikeRelativeFile(path: string): boolean {
  if (/^\.{1,2}[\\/]/.test(path)) return true;
  if (/\s/.test(path.trim()) && !path.includes("/")) return false;
  const segments = path.split(/[\\/]/);
  const first = segments[0] ?? "";
  const last = segments.at(-1) ?? "";
  if (segments.length > 1) {
    // `example.com/docs` is a site without its scheme.
    const dot = first.lastIndexOf(".");
    return !(dot > 0 && WEB_SUFFIXES.has(first.slice(dot + 1).toLowerCase()));
  }
  const dot = last.lastIndexOf(".");
  if (dot <= 0 || dot === last.length - 1) return false;
  return !WEB_SUFFIXES.has(last.slice(dot + 1).toLowerCase());
}

/**
 * The local file a Markdown destination names, or `null` for a web URL, an
 * anchor, a network share or a `~` path. Mirrors the daemon's
 * `message_images::paths::local_target`, so what the view links is what the
 * daemon will agree an agent named.
 */
export function parseLocalRef(raw: string | undefined | null): LocalRef | null {
  if (!raw) return null;
  let value = raw.trim();
  if (value.startsWith("<") && value.endsWith(">")) value = value.slice(1, -1).trim();
  if (!value || value.startsWith("#") || value.startsWith("?")) return null;

  let path: string;
  let hash = "";
  let absolute: boolean;
  if (/^file:/i.test(value)) {
    let url: URL;
    try {
      url = new URL(value);
    } catch {
      return null;
    }
    if (url.protocol !== "file:") return null;
    // `file://server/share` is a network path.
    if (url.hostname && url.hostname.toLowerCase() !== "localhost") return null;
    path = safeDecode(url.pathname);
    if (/^\/[A-Za-z]:\//.test(path)) path = path.slice(1);
    hash = url.hash;
    absolute = true;
  } else {
    if (ENCODED_DRIVE.test(value)) value = safeDecode(value);
    if (value.startsWith("//") || value.startsWith("\\\\") || hasScheme(value)) return null;
    const at = value.lastIndexOf("#");
    path = at >= 0 ? value.slice(0, at) : value;
    hash = at >= 0 ? value.slice(at) : "";
    path = safeDecode(path);
    absolute = path.startsWith("/") || DRIVE.test(path);
  }

  let line: number | undefined;
  let column: number | undefined;
  const suffix = POSITION_SUFFIX.exec(path);
  // `C:42` would leave a bare drive letter: that is not a path with a line.
  if (suffix && !/^[A-Za-z]$/.test(path.slice(0, suffix.index))) {
    path = path.slice(0, suffix.index);
    line = positive(suffix[1]);
    column = positive(suffix[2]);
  } else {
    const anchored = POSITION_HASH.exec(hash);
    if (anchored) {
      line = positive(anchored[1]);
      column = positive(anchored[2]);
    }
  }
  if (!path || path.startsWith("~") || path.startsWith("\\\\")) return null;
  if (!absolute && !looksLikeRelativeFile(path)) return null;
  return {
    path,
    absolute,
    ...(line === undefined ? {} : { line }),
    ...(column === undefined ? {} : { column }),
  };
}

/**
 * {@link parseLocalRef}, and a path in the home folder (`~/notes.md`) as well.
 * Whose home it is only the thread's computer knows, and a `~` path is never
 * read (ADR-128): it counts as outside every workspace, so its path is copied.
 */
export function parseFileRef(raw: string | undefined | null): LocalRef | null {
  const value = raw?.trim() ?? "";
  if (!/^~[\\/]/.test(value)) return parseLocalRef(raw);
  const ref = parseLocalRef(`/${value.slice(2)}`);
  return ref && { ...ref, path: `~${ref.path}` };
}

/** What a path in a sentence does not hold, and a command, a glob or a template does. */
const NOT_A_PATH = /[<>*${}|&"'`=,;\n]|\.{3}|…|^[-@#?!]/;
/** `.ts`, `.mp3`, `.7z`, but not the `.5` of a number. */
const EXTENSION = /\.(?=[A-Za-z0-9]*[A-Za-z])[A-Za-z0-9]{1,10}$/;
/** Files known by name alone. */
const KNOWN_FILES = new Set([
  "Brewfile",
  "Caddyfile",
  "Dockerfile",
  "Gemfile",
  "Jenkinsfile",
  "Justfile",
  "Makefile",
  "Procfile",
  "Rakefile",
  "Vagrantfile",
]);
/** Ends of a host name, whose `:443` is a port and not a line. */
const HOST_SUFFIX =
  /\.(?:com|org|net|io|dev|app|ai|co|me|gg|edu|gov|local|localhost|internal|lan)$/i;

/**
 * The file a span of inline code names (`src/a.ts:42`), or `null`.
 *
 * Code spans hold far more than paths, so this asks for more than a link
 * does: a folder and an extension, a name like `Dockerfile`, or a file name
 * with a line. Spaces are read only in an absolute path; `cat src/a.ts` is a
 * command. Whether the file exists is not asked: opening it says so.
 */
export function parseInlineCodeRef(raw: string): LocalRef | null {
  const text = raw.trim();
  if (!text || text.length > 300 || NOT_A_PATH.test(text)) return null;
  const bare = !/[\\/]/.test(text);
  const ref = parseFileRef(bare ? `./${text}` : text);
  if (!ref) return null;
  const path = bare ? ref.path.slice(2) : ref.path;
  if (/[\\/]$/.test(path) || (/\s/.test(path) && !ref.absolute)) return null;
  const name = fileBasename(path);
  if (!KNOWN_FILES.has(name)) {
    if (!EXTENSION.test(name)) return null;
    if (bare && (ref.line === undefined || HOST_SUFFIX.test(name))) return null;
  }
  return { ...ref, path };
}

/** Folds `.` and `..` segments, never above the root. */
function collapse(segments: string[]): string[] {
  const out: string[] = [];
  for (const segment of segments) {
    if (segment === "" || segment === ".") continue;
    if (segment === "..") out.pop();
    else out.push(segment);
  }
  return out;
}

/**
 * The workspace-relative path (with `/`) of a file reference, or `null` when
 * it is outside the workspace. A relative reference is already relative.
 * Drive paths compare case-insensitively with either slash, as Windows does.
 */
export function workspaceRelative(ref: LocalRef, workspace: string): string | null {
  if (!ref.absolute) {
    const segments = ref.path.replace(/\\/g, "/").split("/");
    // A relative link cannot climb out of the workspace.
    if (segments.includes("..")) return null;
    const relative = collapse(segments).join("/");
    return relative || null;
  }
  const windows = isWindowsDrivePath(ref.path) || isWindowsDrivePath(workspace);
  const split = (value: string) => collapse(value.split(windows ? /[\\/]/ : "/"));
  const file = split(ref.path);
  const root = split(workspace.trim());
  if (root.length === 0 || file.length <= root.length) return null;
  const same = (a: string, b: string) => (windows ? a.toLowerCase() === b.toLowerCase() : a === b);
  for (let index = 0; index < root.length; index += 1) {
    if (!same(root[index] ?? "", file[index] ?? "")) return null;
  }
  return file.slice(root.length).join("/");
}

/** The last segment of a path in either spelling. */
export function fileBasename(path: string): string {
  const segments = path.split(/[\\/]/).filter(Boolean);
  return segments.at(-1) ?? path;
}

const IMAGE_EXTENSIONS = new Set(["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "svg"]);

/** Whether the daemon would show this path as an image (by its extension). */
export function isImagePath(path: string): boolean {
  const name = fileBasename(path);
  const dot = name.lastIndexOf(".");
  return dot > 0 && IMAGE_EXTENSIONS.has(name.slice(dot + 1).toLowerCase());
}

/** `:42` or `:42:7` for a reference's position, or nothing. */
export function positionSuffix(ref: Pick<LocalRef, "line" | "column">): string {
  if (!ref.line) return "";
  return `:${ref.line}${ref.column ? `:${ref.column}` : ""}`;
}

/**
 * Whether a link's text is just its destination (`[/repo/a.ts:4](/repo/a.ts:4)`
 * or a tail of it, `[a.ts:4](…)`). Such a link is shown as the file's name and
 * line rather than the whole path.
 */
export function labelIsThePath(label: string, ref: LocalRef): boolean {
  const text = label.trim();
  if (!text) return true;
  const asRef = parseLocalRef(text.includes("/") || text.includes("\\") ? text : `./${text}`);
  const normalize = (value: string) =>
    value
      .replace(/\\/g, "/")
      .replace(/^\.\//, "")
      .replace(/^file:\/\/(localhost)?/i, "");
  const target = normalize(ref.path);
  const written = normalize(asRef?.path ?? text);
  const windows = isWindowsDrivePath(ref.path);
  const fold = (value: string) => (windows ? value.toLowerCase() : value);
  if (asRef?.line !== undefined && asRef.line !== ref.line) return false;
  return fold(target) === fold(written) || fold(target).endsWith(`/${fold(written)}`);
}

/**
 * The URL policy for thread messages. react-markdown empties any URL whose
 * scheme it does not know, which turns `C:\shot.png` and `file:///tmp/a.png`
 * into nothing. Local paths are kept (they are never fetched by the webview:
 * the daemon resolves them); everything else gets the library's safe default.
 */
export function keepLocalUrls(url: string): string {
  if (ENCODED_DRIVE.test(url.trim()) || /^file:/i.test(url.trim())) return url;
  return defaultUrlTransform(url);
}

/**
 * A destination as the daemon reads it: micromark percent-encodes spaces,
 * backslashes and non-ASCII names on the way to the view.
 */
export function destinationForDaemon(url: string): string {
  return /^file:/i.test(url.trim()) ? url : safeDecode(url);
}

type MdastNode = {
  type: string;
  url?: string;
  value?: string;
  data?: { hProperties?: Record<string, unknown> };
  children?: MdastNode[];
  position?: unknown;
};
type CompileContext = {
  stack: MdastNode[];
  resume: () => string;
  sliceSerialize: (token: unknown) => string;
};

/**
 * CommonMark reads the `\.` in `C:\me\.cache\shot.png` as an escape and drops
 * the backslash. Every backslash in a Windows drive path is a separator, so a
 * link, image or definition destination that is one keeps the text as written
 * (after T3 Code's `remarkKeepWindowsPaths`).
 */
function keepWindowsDestination(this: CompileContext, token: unknown) {
  const decoded = this.resume();
  const authored = this.sliceSerialize(token);
  const node = this.stack.at(-1);
  if (node) node.url = DRIVE.test(authored) ? authored : decoded;
}

export function remarkKeepWindowsPaths(this: {
  data: () => { fromMarkdownExtensions?: unknown[] };
}) {
  const data = this.data();
  if (!data.fromMarkdownExtensions) data.fromMarkdownExtensions = [];
  data.fromMarkdownExtensions.push({
    exit: {
      resourceDestinationString: keepWindowsDestination,
      definitionDestinationString: keepWindowsDestination,
    },
  });
}

/** The attribute {@link remarkInlineFileRefs} leaves on a code span. */
export const CODE_REF_ATTRIBUTE = "data-file-ref";

/**
 * Marks the inline code that names a file, for the `code` component. Code
 * inside a link is left alone: the link says where it goes, and a reference
 * never nests in another.
 */
export function remarkInlineFileRefs() {
  const mark = (node: MdastNode): void => {
    if (node.type === "link" || node.type === "linkReference") return;
    if (node.type === "inlineCode" && parseInlineCodeRef(node.value ?? "")) {
      node.data = {
        ...node.data,
        hProperties: { ...node.data?.hProperties, [CODE_REF_ATTRIBUTE]: "" },
      };
    }
    node.children?.forEach(mark);
  };
  return mark;
}
