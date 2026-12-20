import { useEffect, useState } from "react";

/**
 * A small copy of a picked or pasted image for its tray tile.
 *
 * An `<img>` of the original keeps the whole photo decoded while it shows:
 * a 48-megapixel phone photo is about 190 MB of pixels for a 32 px tile, on
 * the device with the least memory. The phone draws the tile from a copy
 * scaled down once instead (the decode is let go at once), and shows the
 * file icon while it is made.
 */

/** The shorter side of a tile copy, in px: a 32 px tile on a 3x screen, and some. */
export const TILE_SIDE_PX = 128;

/**
 * An object URL of `file` scaled so its shorter side is `side` px (never
 * scaled up), or null where the webview cannot decode it off screen.
 */
export async function tileImageUrl(file: Blob, side = TILE_SIDE_PX): Promise<string | null> {
  if (typeof createImageBitmap !== "function" || typeof document === "undefined") return null;
  const bitmap = await createImageBitmap(file);
  try {
    const scale = Math.min(1, side / Math.max(1, Math.min(bitmap.width, bitmap.height)));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    const context = canvas.getContext("2d");
    if (!context) return null;
    context.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
    return blob ? URL.createObjectURL(blob) : null;
  } finally {
    bitmap.close();
  }
}

/**
 * The tile image for a chip: the small copy where `enabled` (a phone), the
 * original's preview URL elsewhere or where no copy can be made. Null while
 * the copy is being made, so the full photo is never decoded for the tile.
 */
export function useTileUrl(file: Blob, previewUrl: string | null, enabled: boolean): string | null {
  const [tile, setTile] = useState<{ file: Blob; url: string | null } | null>(null);
  useEffect(() => {
    if (!enabled || previewUrl === null) return;
    let disposed = false;
    let made: string | null = null;
    tileImageUrl(file)
      .then((url) => {
        if (disposed) {
          if (url) URL.revokeObjectURL(url);
          return;
        }
        made = url;
        setTile({ file, url });
      })
      .catch(() => {
        if (!disposed) setTile({ file, url: null });
      });
    return () => {
      disposed = true;
      if (made) URL.revokeObjectURL(made);
    };
  }, [file, previewUrl, enabled]);
  if (!enabled || previewUrl === null) return previewUrl;
  if (tile?.file !== file) return null;
  // No copy could be made: the original it is, as before.
  return tile.url ?? previewUrl;
}
