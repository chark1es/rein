/**
 * Prepares one HTML page of a CI artifact for the sandboxed preview frame.
 *
 * The page was written by whoever opened the pull request. It goes through the
 * same preparation as a workspace preview (`loadPreview`): the files it needs
 * are read from the artifact and inlined, and it runs in a frame with an
 * opaque origin. On top of that preview's policy it gets a second one that
 * allows no network at all. A browser applies both, so nothing the first
 * allows (`https:` scripts, `connect-src https:`) works here.
 */
import { base64ToBytes, bytesToBase64 } from "@/features/attachments/persistence";
import { injectCsp } from "@/features/preview/htmlPreview";
import { loadPreview, type PreviewLoad } from "@/features/preview/loadPreview";
import type { ForgeArtifactChunk, FsFileContent } from "@/gen";

/** The largest file the daemon unpacks (`MAX_FILE_BYTES`). */
export const ARTIFACT_MAX_FILE_BYTES = 8 * 1024 * 1024;

/** The page's own inline code and `data:` media, and nothing else. */
export const ARTIFACT_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

const ARTIFACT_CSP_META = `<meta http-equiv="Content-Security-Policy" content="${ARTIFACT_CSP}">`;

/** Adds the no-network policy right after the preview's own trusted prefix. */
export function isolateArtifactPage(srcdoc: string): string {
  const prefix = injectCsp("");
  if (!srcdoc.startsWith(prefix)) {
    // i18n-ignore-next-line: a page without its policy is a bug and must not be shown
    throw new Error("the prepared page does not start with its policy");
  }
  return `${prefix}${ARTIFACT_CSP_META}${srcdoc.slice(prefix.length)}`;
}

/** Reads the part of a file that starts at `offset`. */
export type ArtifactRead = (path: string, offset: number) => Promise<ForgeArtifactChunk>;

/** One whole file, or `null` when it is larger than `limit`. */
async function readWhole(
  read: ArtifactRead,
  path: string,
  limit: number,
): Promise<{ size: number; bytes: Uint8Array | null }> {
  let part = await read(path, 0);
  const size = part.size_bytes;
  if (size > limit) return { size, bytes: null };
  const bytes = new Uint8Array(size);
  let at = 0;
  for (;;) {
    const data = base64ToBytes(part.data_base64);
    const next = part.next_offset;
    // A part that repeats, skips or overruns is a daemon bug, not a file.
    if (!data || at + data.length > size || (next ?? size) !== at + data.length) {
      // i18n-ignore-next-line: shown only for a broken reply
      throw new Error(`incomplete reply for ${path}`);
    }
    bytes.set(data, at);
    at += data.length;
    if (next === null) return { size, bytes };
    if (data.length === 0) {
      // i18n-ignore-next-line: shown only for a broken reply
      throw new Error(`incomplete reply for ${path}`);
    }
    part = await read(path, next);
  }
}

function utf8(bytes: Uint8Array): string | null {
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    return null;
  }
}

/** The prepared, isolated page, or why it cannot be shown. */
export async function loadArtifactPage(path: string, read: ArtifactRead): Promise<PreviewLoad> {
  const loaded = await loadPreview({
    path,
    maxFileBytes: ARTIFACT_MAX_FILE_BYTES,
    read: async (target, asBytes, maxBytes): Promise<FsFileContent> => {
      const { size, bytes } = await readWhole(read, target, maxBytes ?? ARTIFACT_MAX_FILE_BYTES);
      const content = bytes && !asBytes ? utf8(bytes) : null;
      return {
        path: target,
        content,
        etag: null,
        encoding: content === null ? "binary" : "utf-8",
        size_bytes: size,
        binary: bytes !== null && !asBytes && content === null,
        truncated: false,
        bytes_base64: bytes && asBytes ? bytesToBase64(bytes) : null,
        bytes_omitted: bytes === null && asBytes ? "too_large" : null,
        content_omitted: bytes === null && !asBytes ? "too_large" : null,
        modified_at: null,
        hint: null,
      };
    },
  });
  if (!loaded.document) return loaded;
  return {
    ...loaded,
    document: { ...loaded.document, srcdoc: isolateArtifactPage(loaded.document.srcdoc) },
  };
}
