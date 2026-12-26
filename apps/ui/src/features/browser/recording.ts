/**
 * Recording an agent's tab in the desktop app (ADR-280): the shell's pictures
 * of the page, drawn on a canvas the web view records. Nothing is installed or
 * run for it.
 *
 * While the person has control the video stands still: what they do in the
 * tab is not in it, and that time is left out.
 */

/** Between two pictures. */
const EVERY_MS = 250;
/** Longest a recording runs (`MAX_BROWSER_RECORDING_SECS` in rein-protocol). */
const MAX_MS = 300_000;
/** Largest video (`MAX_BROWSER_RECORDING` in rein-protocol). */
const MAX_BYTES = 64 * 1024 * 1024;
/** The video's longest side. */
const MAX_SIDE = 1280;

const KINDS = ["video/mp4;codecs=avc1", "video/mp4", "video/webm;codecs=vp8", "video/webm"];

/** Whether pictures may be taken now, or never again. */
export type Allowed = "yes" | "wait" | "gone";

export type Recording = {
  /** Ends it; null when nothing was recorded. */
  finish: () => Promise<{ file: File; seconds: number } | null>;
};

const running = new Map<string, Recording>();

export function isRecording(tab: string): boolean {
  return running.has(tab);
}

export function takeRecording(tab: string): Recording | null {
  const recording = running.get(tab) ?? null;
  running.delete(tab);
  return recording;
}

/** The kind of video this web view can make, if any. */
export function videoKind(): string | null {
  if (typeof MediaRecorder === "undefined") return null;
  if (typeof HTMLCanvasElement.prototype.captureStream !== "function") return null;
  return KINDS.find((kind) => MediaRecorder.isTypeSupported(kind)) ?? null;
}

function draw(canvas: HTMLCanvasElement, picture: ImageBitmap): void {
  const context = canvas.getContext("2d");
  if (!context) return;
  // A tab may be resized meanwhile: its page is fitted into the first size.
  const scale = Math.min(canvas.width / picture.width, canvas.height / picture.height);
  const width = picture.width * scale;
  const height = picture.height * scale;
  context.fillStyle = "#000";
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.drawImage(
    picture,
    (canvas.width - width) / 2,
    (canvas.height - height) / 2,
    width,
    height,
  );
}

/**
 * Records `tab`, whose pictures `shoot` takes, while `allowed` says so.
 * Resolves once the first picture is in, or to false when this web view
 * cannot record.
 */
export async function startRecording(
  tab: string,
  shoot: () => Promise<Blob>,
  allowed: () => Allowed,
): Promise<boolean> {
  const kind = videoKind();
  if (!kind) return false;
  const first = await createImageBitmap(await shoot());
  const canvas = document.createElement("canvas");
  const scale = Math.min(1, MAX_SIDE / Math.max(first.width, first.height));
  // Encoders take even sizes only.
  canvas.width = Math.max(2, Math.floor((first.width * scale) / 2) * 2);
  canvas.height = Math.max(2, Math.floor((first.height * scale) / 2) * 2);
  draw(canvas, first);
  first.close();

  const recorder = new MediaRecorder(canvas.captureStream(), {
    mimeType: kind,
    videoBitsPerSecond: 1_500_000,
  });
  const parts: Blob[] = [];
  let bytes = 0;
  let recorded = 0;
  let over = false;
  recorder.ondataavailable = (event) => {
    if (!event.data.size) return;
    parts.push(event.data);
    bytes += event.data.size;
  };
  const stopped = new Promise<void>((resolve) => {
    recorder.onstop = () => resolve();
    recorder.onerror = () => resolve();
  });
  const end = () => {
    if (over) return;
    over = true;
    if (recorder.state !== "inactive") recorder.stop();
    for (const track of recorder.stream.getTracks()) track.stop();
  };
  const loop = async () => {
    let last = performance.now();
    while (!over) {
      await new Promise((resolve) => setTimeout(resolve, EVERY_MS));
      const now = performance.now();
      const state = allowed();
      if (state === "gone") {
        // Nobody can ask for it any more.
        running.delete(tab);
        end();
        parts.length = 0;
        return;
      }
      if (over) return;
      if (state === "wait") {
        if (recorder.state === "recording") recorder.pause();
      } else {
        if (recorder.state === "paused") recorder.resume();
        else recorded += now - last;
        const picture = await shoot()
          .then((image) => createImageBitmap(image))
          .catch(() => null);
        // The person took over while it was made: it stays out.
        if (picture && allowed() === "yes") draw(canvas, picture);
        picture?.close();
      }
      last = now;
      if (recorded >= MAX_MS || bytes >= MAX_BYTES) end();
    }
  };
  recorder.start(1000);
  running.set(tab, {
    finish: async () => {
      end();
      await stopped;
      if (!bytes) return null;
      const type = kind.split(";")[0] ?? kind;
      const name = `browser-recording-${Date.now()}.${type.split("/")[1]}`;
      return {
        file: new File(parts, name, { type }),
        seconds: Math.max(1, Math.round(recorded / 1000)),
      };
    },
  });
  void loop();
  return true;
}
