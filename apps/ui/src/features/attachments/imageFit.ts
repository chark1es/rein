import { isPhoneApp } from "@/lib/platform/phoneStart";
import { isTouchPrimary } from "@/lib/softwareKeyboard";

/**
 * Gets a picked image ready for a model before it uploads (ADR-253).
 *
 * No provider reads HEIC, AVIF, BMP or TIFF, so where the webview can decode
 * one it goes up as a JPEG or PNG. A phone also sends its photos and
 * screenshots at the size a model gets them, not as 4 to 8 MB over a mobile
 * connection. Elsewhere a PNG or JPEG goes up as it is, since the agent may be
 * asked to use the file itself; the daemon fits the copy the model sees. That
 * daemon rule is also the safety net for whatever this leaves alone.
 */

/** The longest side a model is sent, in px; the daemon's `MAX_IMAGE_SIDE`. */
export const MODEL_IMAGE_SIDE = 2000;

const JPEG_QUALITY = 0.85;

type FittedType = "image/png" | "image/jpeg";

export type ImagePlan = {
  /** What the image is encoded as. */
  type: FittedType;
  /** Encode it even when it is small enough, because its format is the problem. */
  always: boolean;
};

const BY_EXTENSION: Record<string, string> = {
  avif: "image/avif",
  bmp: "image/bmp",
  heic: "image/heic",
  heif: "image/heif",
  jpeg: "image/jpeg",
  jpg: "image/jpeg",
  png: "image/png",
  tif: "image/tiff",
  tiff: "image/tiff",
};

/**
 * What to make of a picked file, or null to upload it untouched: anything that
 * is no image, an SVG (the agent reads its markup), and a GIF or WebP, which
 * may move.
 */
export function imagePlan(file: Pick<File, "name" | "type">, phone: boolean): ImagePlan | null {
  // What does not know HEIC leaves its type empty, or calls it plain bytes
  // (Android's document picker, a native dialog): the name says what it is.
  const extension = file.name.split(".").pop()?.toLowerCase() ?? "";
  const type = file.type.toLowerCase();
  switch (type === "" || type === "application/octet-stream" ? BY_EXTENSION[extension] : type) {
    case "image/heic":
    case "image/heif":
    case "image/avif":
      return { type: "image/jpeg", always: true };
    case "image/bmp":
    case "image/tiff":
      return { type: "image/png", always: true };
    case "image/jpeg":
    case "image/jpg":
      return phone ? { type: "image/jpeg", always: false } : null;
    case "image/png":
      return phone ? { type: "image/png", always: false } : null;
    default:
      return null;
  }
}

/** `width` x `height` scaled down to fit a model, never up. */
export function fittedSize(width: number, height: number): { width: number; height: number } {
  const scale = Math.min(1, MODEL_IMAGE_SIDE / Math.max(1, width, height));
  return {
    width: Math.max(1, Math.round(width * scale)),
    height: Math.max(1, Math.round(height * scale)),
  };
}

/** `photo.HEIC` as `photo.jpg`; a name that already fits its type stays. */
function nameFor(name: string, from: string, type: FittedType): string {
  if (from === type || (from === "image/jpg" && type === "image/jpeg")) return name;
  const stem = name.replace(/\.[^.]*$/, "") || "image";
  return `${stem}.${type === "image/jpeg" ? "jpg" : "png"}`;
}

async function encodeFor(file: File, plan: ImagePlan): Promise<File> {
  const bitmap = await createImageBitmap(file, { imageOrientation: "from-image" });
  try {
    const size = fittedSize(bitmap.width, bitmap.height);
    if (!plan.always && size.width === bitmap.width && size.height === bitmap.height) return file;
    const canvas = document.createElement("canvas");
    canvas.width = size.width;
    canvas.height = size.height;
    const context = canvas.getContext("2d");
    if (!context) return file;
    if (plan.type === "image/jpeg") {
      // A JPEG has no transparency; without this it would turn black.
      context.fillStyle = "#fff";
      context.fillRect(0, 0, size.width, size.height);
    }
    context.imageSmoothingQuality = "high";
    context.drawImage(bitmap, 0, 0, size.width, size.height);
    const blob = await new Promise<Blob | null>((resolve) =>
      canvas.toBlob(resolve, plan.type, JPEG_QUALITY),
    );
    if (!blob || blob.size === 0) return file;
    return new File([blob], nameFor(file.name, file.type.toLowerCase(), plan.type), {
      type: plan.type,
      lastModified: file.lastModified,
    });
  } finally {
    bitmap.close();
  }
}

/** One image is decoded at a time: a 48-megapixel photo is 190 MB of pixels. */
let queue: Promise<unknown> = Promise.resolve();

/**
 * The step that readies `file` for its upload, or null when it goes up
 * untouched. The step never fails: an image the webview cannot decode is
 * uploaded as it was picked, and the agent gets its path.
 */
export function imagePreparation(
  file: File,
  phone = isPhoneApp() || isTouchPrimary(),
): (() => Promise<File>) | null {
  const plan = imagePlan(file, phone);
  if (!plan || typeof createImageBitmap !== "function" || typeof document === "undefined") {
    return null;
  }
  return () => {
    const fitted = queue.then(() => encodeFor(file, plan)).catch(() => file);
    queue = fitted;
    return fitted;
  };
}
