import type { IBufferLine, ILink, ILinkProvider, Terminal } from "@xterm/xterm";

import { previewLinkOpens } from "@/features/preview/previewLink";
import { isLocalLink, openLocalLink } from "@/lib/browserLinks";
import type { ReinClient } from "@/lib/client/client";
import {
  isWindowsDrivePath,
  type LocalRef,
  parseLocalRef,
  workspaceRelative,
} from "@/lib/fileRefs";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { openInIde } from "@/lib/store/appStore";

/**
 * Opens a link clicked in a terminal. `localhost` is the terminal's computer,
 * so a plain click opens it inside rein, as the same link in a message does
 * (ADR-148); anything else goes to the system browser. Only web addresses
 * open: a program chooses what an OSC 8 link points at.
 */
export function openTerminalLink(
  uri: string,
  threadId: string | null,
  event: Parameters<typeof previewLinkOpens>[0] = {},
): void {
  if (!/^https?:\/\//i.test(uri)) return;
  if (threadId && isLocalLink(uri) && previewLinkOpens(event) && openLocalLink(uri, threadId)) {
    return;
  }
  void openExternalUrl(uri);
}

/** A place in a file that a line of output names. */
export type FileMention = {
  /** The path as written. */
  path: string;
  line: number;
  /** Where the text that names it starts, and its length. */
  start: number;
  length: number;
  /** What the same text names if this file does not exist. */
  otherwise?: FileMention[];
};

/**
 * The few shapes compilers, test runners and linters share. Each captures the
 * path, then the line. No rule is made for one tool.
 */
const MENTIONS: readonly RegExp[] = [
  // src/a.ts:12:5, C:\src\a.rs:12
  /((?:\b[A-Za-z]:[\\/])?[^\s"'`<>|*:]+):(\d+)(?::\d+)?/g,
  // src/a.ts(12,5), and app/(shop)/a(1).ts(12,5)
  /((?:\b[A-Za-z]:[\\/])?[^\s"'`<>|*:]+)\((\d+)(?:,\d+)?\)(?!\w|[.\\/-]\w)/g,
  // File "src/a.py", line 12
  /File "([^"]+)", line (\d+)/g,
];

/**
 * The file a path in the output names, or null for an address and the like. It
 * stands there as it is: `#`, `?` and `%20` are part of a name here, where in a
 * Markdown link they are not.
 */
function terminalRef(path: string): LocalRef | null {
  const ref = parseLocalRef(path.replace(/[#?%]/g, "_"));
  return ref && { ...ref, path };
}

/**
 * `at run (src/a.ts:1:2)`, `[src/a.ts:3]`: what opens before the path and
 * closes after the line is not part of it. `app/[id]/(shop)` closes its own.
 */
function insideBrackets(written: string): string {
  let closed = 0;
  for (let index = written.length - 1; index >= 0; index -= 1) {
    const sign = written[index] ?? "";
    if (")]}".includes(sign)) closed += 1;
    else if ("([{".includes(sign)) {
      if (closed === 0) return written.slice(index + 1);
      closed -= 1;
    }
  }
  return written;
}

/** A place in a file under the workspace, whose name may have spaces. Bounded: prose goes on. */
const BELOW_ROOT =
  /^([\\/][^"'`<>|*:\t]{0,300}?[^\s"'`<>|*:])(?::(\d+)(?::\d+)?|\((\d+)(?:,\d+)?\))(?!\w|[.\\/-]\w)/;

/**
 * Positions written as a full path with spaces in it, which the patterns above
 * end at. Only the known folder says where such a path starts.
 */
function spacedMentions(text: string, workspace: string): FileMention[] {
  const windows = isWindowsDrivePath(workspace);
  const plain = (value: string) =>
    windows ? value.replaceAll("\\", "/").replace(/[A-Z]/g, (c) => c.toLowerCase()) : value;
  const root = plain(workspace.trim()).replace(/\/+$/, "");
  if (!root) return [];
  const line = plain(text);
  const starts: number[] = [];
  for (let at = line.indexOf(`${root}/`); at >= 0; at = line.indexOf(`${root}/`, at + 1)) {
    // The end of a longer path is another folder.
    if (!/[\w.~\\/-]/.test(line[at - 1] ?? "")) starts.push(at);
  }
  return starts.flatMap((start, index) => {
    const below = start + root.length;
    const match = BELOW_ROOT.exec(text.slice(below, starts[index + 1]));
    const at = Number.parseInt(match?.[2] ?? match?.[3] ?? "", 10);
    if (!match || !at) return [];
    const path = text.slice(start, below + (match[1] ?? "").length);
    if (!path.includes(" ")) return [];
    return [{ path, line: at, start, length: root.length + match[0].length }];
  });
}

/** The file positions `text` names, whether or not the files exist. */
export function fileMentions(text: string, workspace = ""): FileMention[] {
  const spaced = spacedMentions(text, workspace);
  const found: FileMention[] = [...spaced];
  for (const pattern of MENTIONS) {
    for (const match of text.matchAll(pattern)) {
      const written = match[1] ?? "";
      const path = insideBrackets(written);
      const line = Number.parseInt(match[2] ?? "", 10);
      // A version, a time or an address with a port.
      if (!line || /^[\d.]*$/.test(path)) continue;
      if (!terminalRef(path)) continue;
      const start = match.index + (written.length - path.length);
      const length = match[0].length - (written.length - path.length);
      const within = spaced.find(
        (each) => start < each.start + each.length && each.start < start + length,
      );
      if (within) {
        // Part of the folder's own name is no file. A later word may be one,
        // when the text before it was prose.
        const name = workspace.trim().length + 1;
        const prose = text.slice(within.start + name).search(/\s/);
        if (prose >= 0 && start > within.start + name + prose) {
          within.otherwise = [...(within.otherwise ?? []), { path, line, start, length }];
        }
        continue;
      }
      if (found.some((each) => start < each.start + each.length && each.start < start + length)) {
        continue;
      }
      found.push({ path, line, start, length });
    }
  }
  return found;
}

/** How long a listed folder answers for the files in it. */
const LISTING_TTL_MS = 5_000;
/** Folders remembered at once. */
const LISTINGS_MAX = 50;
/** Wrapped rows read as one line, so a huge line stays cheap to point at. */
const WRAP_MAX = 12;

type Place = { x: number; y: number };

/** One line of output across its wrapped rows, with each character's cell. */
function logicalLine(term: Terminal, y: number): { text: string; places: Place[] } {
  const buffer = term.buffer.active;
  let first = y - 1;
  while (first > 0 && y - 1 - first < WRAP_MAX && buffer.getLine(first)?.isWrapped) first -= 1;
  let text = "";
  const places: Place[] = [];
  for (let row = first; row < first + 2 * WRAP_MAX; row += 1) {
    const line: IBufferLine | undefined = buffer.getLine(row);
    if (!line || (row > first && !line.isWrapped)) break;
    for (let x = 0; x < line.length; x += 1) {
      const cell = line.getCell(x);
      // The second half of a wide character.
      if (!cell || cell.getWidth() === 0) continue;
      const chars = cell.getChars() || " ";
      for (let index = 0; index < chars.length; index += 1) places.push({ x: x + 1, y: row + 1 });
      text += chars;
    }
  }
  return { text, places };
}

/**
 * Links `path:line` in the output to the file in rein's IDE. Paths are read
 * against the folder the terminal opened in, and only a file the workspace
 * listing holds is underlined.
 */
export function terminalFileLinks(
  term: Terminal,
  where: { client: ReinClient; host: string; workspace: string },
): ILinkProvider {
  const listings = new Map<string, { at: number; files: Promise<ReadonlySet<string>> }>();
  const filesIn = (folder: string): Promise<ReadonlySet<string>> => {
    const known = listings.get(folder);
    if (known && Date.now() - known.at < LISTING_TTL_MS) return known.files;
    const files = where.client
      .request({ type: "fs_list", host: where.host, workspace: where.workspace, path: folder })
      .then(
        ({ listing }): ReadonlySet<string> =>
          new Set(
            listing.entries.filter((each) => each.kind !== "directory").map((each) => each.path),
          ),
      )
      // No such folder, no file access, or offline: nothing to link.
      .catch((): ReadonlySet<string> => new Set());
    listings.delete(folder);
    listings.set(folder, { at: Date.now(), files });
    const oldest = listings.keys().next().value;
    if (listings.size > LISTINGS_MAX && oldest !== undefined) listings.delete(oldest);
    return files;
  };

  const linksFor = async (mention: FileMention, places: Place[]): Promise<ILink[]> => {
    const link = await linkFor(mention, places);
    if (link) return [link];
    const rest = await Promise.all((mention.otherwise ?? []).map((each) => linkFor(each, places)));
    return rest.filter((each): each is ILink => each !== null);
  };

  const linkFor = async (mention: FileMention, places: Place[]): Promise<ILink | null> => {
    const ref = terminalRef(mention.path);
    const path = ref ? workspaceRelative(ref, where.workspace) : null;
    const start = places[mention.start];
    const end = places[mention.start + mention.length - 1];
    if (!path || !start || !end) return null;
    const files = await filesIn(path.split("/").slice(0, -1).join("/"));
    if (!files.has(path)) return null;
    return {
      range: { start, end },
      text: `${mention.path}:${mention.line}`,
      activate: () => openInIde(path, mention.line),
    };
  };

  return {
    provideLinks(y, callback) {
      const { text, places } = logicalLine(term, y);
      const mentions = fileMentions(text, where.workspace);
      if (mentions.length === 0) {
        callback(undefined);
        return;
      }
      void Promise.all(mentions.map((mention) => linksFor(mention, places))).then((links) =>
        callback(links.flat()),
      );
    },
  };
}
