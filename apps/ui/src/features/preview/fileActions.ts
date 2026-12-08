import type { HostId } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { i18n } from "@/lib/i18n";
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

/**
 * Saves one workspace file to this device. The daemon sends the bytes in one
 * answer, so a file past its read cap is refused with its size rather than
 * cut short.
 */
export async function downloadWorkspaceFile(
  host: HostId,
  workspace: string,
  path: string,
): Promise<boolean> {
  const name = path.split(/[\\/]/).pop() || path;
  try {
    const response = await getClient().request({
      type: "fs_read",
      host,
      workspace,
      path,
      bytes_base64: true,
    });
    if (response.type !== "fs_file") return false;
    const file = response.file;
    if (file.bytes_omitted === "too_large" || file.bytes_base64 === null) {
      pushToast({
        title: i18n.t("ide:workspace.downloadTooLarge", { name }),
        variant: "error",
      });
      return false;
    }
    const bytes = decodeBase64(file.bytes_base64);
    const url = URL.createObjectURL(new Blob([bytes as BlobPart]));
    const link = document.createElement("a");
    link.href = url;
    link.download = name;
    link.rel = "noopener";
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 30_000);
    return true;
  } catch (cause) {
    pushToast({
      title: i18n.t("ide:workspace.downloadFailed", { name }),
      description: toProtoError(cause).message,
      variant: "error",
    });
    return false;
  }
}
