import type { IBufferLine, ILink, ILinkProvider, Terminal } from "@xterm/xterm";

import { previewLinkOpens } from "@/features/preview/previewLink";
import { isLocalLink, openLocalLink } from "@/lib/browserLinks";
import type { ReinClient } from "@/lib/client/client";
import { parseLocalRef, workspaceRelative } from "@/lib/fileRefs";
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
};

/**
 * Consume a whole quoted path (even when it turns out not to link) or a
 * whole bare word. A suffix inside a path with spaces is never a candidate.
 */
export function fileTokens(text: string) {
  return text.matchAll(/"[^"]*"|'[^']*'|`[^`]*`|[^\s"'`<>|]+/g);
}

// Search for the *delimiter*, never a greedy path at each possible start.
const POSITION = /:(\d+)(?::\d+)?|\((\d+)(?:,\d+)?\)/;
const AFTER_QUOTE = /:(\d+)(?::\d+)?|\((\d+)(?:,\d+)?\)|, line (\d+)/y;

function localPath(path: string) {
  // A quoted relative filename with spaces is unambiguous here. Markdown
  // needs a slash to tell it apart from prose.
  const bare = /\s/.test(path) && !/[/:]/.test(path) && !/^[\\~?#]/.test(path);
  return parseLocalRef(bare ? `./${path}` : path);
}

/** The file positions `text` names, whether or not the files exist. */
export function fileMentions(text: string): FileMention[] {
  const found: FileMention[] = [];
  for (const token of fileTokens(text)) {
    let start = token.index;
    let end = start + token[0].length;
    const quoted = /^["'`]/.test(token[0]);
    const word = quoted ? token[0].slice(1, -1) : token[0];
    if (/:\/\//.test(word)) continue;
    AFTER_QUOTE.lastIndex = end;
    const after = quoted ? AFTER_QUOTE.exec(text) : null;
    const position = after ?? POSITION.exec(word);
    if (!position) continue;
    let path = after ? word : word.slice(0, position.index);
    if (!quoted && /[?*]/.test(path)) continue;
    if (after) {
      end += after[0].length;
      if (after[3] && text.slice(start - 5, start) === "File ") start -= 5;
    } else if (quoted) {
      if (position.index + position[0].length !== word.length) continue;
    } else {
      // `at run (src/a.ts:1:2)`, `[src/a.ts:3]`: discard an unmatched opener.
      const open = Math.max(path.lastIndexOf("("), path.lastIndexOf("["), path.lastIndexOf("{"));
      const close = Math.max(path.lastIndexOf(")"), path.lastIndexOf("]"), path.lastIndexOf("}"));
      end = start + position.index + position[0].length;
      if (open > close) {
        start += open + 1;
        path = path.slice(open + 1);
      }
    }
    const line = Number(position[1] ?? position[2] ?? position[3]);
    if (!line || !Number.isSafeInteger(line) || /^[\d.]*$/.test(path) || !localPath(path)) continue;
    found.push({ path, line, start, length: end - start });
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

  const linkFor = async (mention: FileMention, places: Place[]): Promise<ILink | null> => {
    const ref = localPath(mention.path);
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
      const mentions = fileMentions(text);
      if (mentions.length === 0) {
        callback(undefined);
        return;
      }
      void Promise.all(mentions.map((mention) => linkFor(mention, places))).then((links) =>
        callback(links.filter((link): link is ILink => link !== null)),
      );
    },
  };
}
