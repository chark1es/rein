import { downloadFile, saveFile } from "@/features/attachments/download";
import type { HostId } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { formatNumber, i18n } from "@/lib/i18n";
import { shareFile, shareRoute } from "@/lib/platform/share";
import { getClient } from "@/lib/store/appStore";
import { pushToast } from "@/lib/toast";

/** Whether the panel renders this file as Markdown rather than as a page. */
export function isMarkdownPath(path: string): boolean {
  const clean = path.trim().split(/[?#]/, 1)[0] ?? "";
  return /\.(md|markdown|mdx)$/i.test(clean);
}

/**
 * A workspace-relative path as an absolute one, in the workspace's own
 * separator style (a Windows host's root uses backslashes).
 */
export function absolutePath(workspace: string, relative: string): string {
  const windows = workspace.includes("\\") && !workspace.includes("/");
  const separator = windows ? "\\" : "/";
  const root = workspace.replace(/[\\/]+$/, "");
  const tail = relative.replace(/^[\\/]+/, "").replace(/[\\/]/g, separator);
  return tail ? `${root}${separator}${tail}` : root;
}

/** Copies text and says so; a refused clipboard says that instead. */
export async function copyPath(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    pushToast({ title: i18n.t("ide:workspace.pathCopied"), variant: "success", ttlMs: 2000 });
  } catch {
    pushToast({ title: i18n.t("ide:workspace.copyFailed"), variant: "error" });
  }
}

/** Standard base64 to bytes. */
export function decodeBase64(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

/** The most an older daemon sends of a file, in the one answer it has for it. */
const ONE_FRAME_KIB = 360;

/**
 * Saves one workspace file to this device: a download, or the share sheet in
 * the phone apps, which cannot download. The daemon streams the bytes
 * (ADR-256); an older one sends them in one answer and refuses a file past its
 * read cap rather than cutting it short.
 */
export async function downloadWorkspaceFile(
  host: HostId,
  workspace: string,
  path: string,
): Promise<boolean> {
  const name = path.split(/[\\/]/).pop() || path;
  const failed = (description?: string) => {
    pushToast({
      title: i18n.t("ide:workspace.downloadFailed", { name }),
      ...(description ? { description } : {}),
      variant: "error",
    });
    return false;
  };
  try {
    const client = getClient();
    let bytes: Uint8Array;
    if (client.fsDownload) {
      ({ bytes } = await downloadFile(client, { host, workspace, path }));
    } else {
      const response = await client.request({
        type: "fs_read",
        host,
        workspace,
        path,
        bytes_base64: true,
      });
      if (response.type !== "fs_file") return false;
      const { file } = response;
      if (file.bytes_omitted === "too_large" || file.bytes_base64 === null) {
        const limit = `${formatNumber(ONE_FRAME_KIB)} KiB`;
        pushToast({
          title: i18n.t("ide:workspace.downloadTooLarge", { name, limit }),
          variant: "error",
        });
        return false;
      }
      bytes = decodeBase64(file.bytes_base64);
    }
    const file = new File([bytes as BlobPart], name);
    if (shareRoute() === "native") {
      const shared = await shareFile(file);
      return shared === "failed" ? failed() : shared === "shared";
    }
    saveFile(file, name);
    return true;
  } catch (cause) {
    return failed(toProtoError(cause).message);
  }
}
