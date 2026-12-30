// @vitest-environment jsdom

import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { moveLocalThreadDraft } from "@/lib/drafts";
import { ensureNamespaces } from "@/lib/i18n";
import { isBusy } from "@/lib/platform/otaSafeApply";

await ensureNamespaces(["composer"]);

// jsdom has no object URLs; image chips make one for their preview.
URL.createObjectURL = vi.fn(() => "blob:preview");
URL.revokeObjectURL = vi.fn();

/** Which client each upload was made with. */
const made = vi.hoisted(() => ({ clients: [] as unknown[], started: 0 }));
const FRONT = vi.hoisted(() => ({ name: "front" }));

vi.mock("@/lib/store/appStore", () => ({ getClient: () => FRONT }));

const toasts = vi.hoisted(() => ({ pushToast: vi.fn() }));
vi.mock("@/lib/toast", () => toasts);

vi.mock("./upload", async (original) => {
  const actual = await original<typeof import("./upload")>();
  class AttachmentUploader {
    mime = "image/png";
    constructor(client: unknown) {
      made.clients.push(client);
    }
    getSnapshot() {
      return {
        phase: "queued",
        totalBytes: 0,
        sentBytes: 0,
        blob: null,
        failure: null,
      };
    }
    subscribe() {
      return () => undefined;
    }
    start() {
      made.started += 1;
      return Promise.resolve();
    }
    cancel() {}
    retry() {
      return Promise.resolve();
    }
  }
  return { ...actual, AttachmentUploader };
});

const { addAttachmentFiles, clearAttachmentDrafts, useAttachmentDrafts } = await import(
  "./use-attachments"
);
const { MAX_ATTACHMENTS } = await import("./chunker");
const { threadTrayKey } = await import("./persistence");

let latest: ReturnType<typeof useAttachmentDrafts> | undefined;

function Probe({ trayKey, enabled = true }: { trayKey: string; enabled?: boolean }) {
  latest = useAttachmentDrafts(trayKey, { enabled, disabledReason: enabled ? null : "Offline" });
  return null;
}

afterEach(() => {
  cleanup();
  clearAttachmentDrafts(() => true);
  made.clients = [];
  made.started = 0;
  latest = undefined;
  toasts.pushToast.mockClear();
});

const late = vi.fn();

function Composer({ enabled, accepts }: { enabled: boolean; accepts: boolean }) {
  latest = useAttachmentDrafts("tray-accepts", {
    enabled,
    disabledReason: enabled ? null : "Files wait",
    accepts,
    refusal: accepts ? null : "Not during an edit",
    onLateFiles: late,
  });
  return <input ref={latest.inputRef} type="file" aria-label="picker" />;
}

function Picker({ trayKey }: { trayKey: string }) {
  latest = useAttachmentDrafts(trayKey, { enabled: true, disabledReason: null });
  return <input ref={latest.inputRef} type="file" aria-label="picker" />;
}

/** `count` small files named after `prefix`. */
function someFiles(count: number, prefix = "f"): File[] {
  return Array.from(
    { length: count },
    (_, index) => new File([new Uint8Array([index + 1])], `${prefix}-${index}.png`),
  );
}

/** The title of the last toast raised. */
function lastToastTitle(): string | undefined {
  return (toasts.pushToast.mock.calls.at(-1)?.[0] as { title?: string } | undefined)?.title;
}

describe("adding files from outside the composer", () => {
  it("uploads with the computer the files are for, not the one in front", () => {
    const bound = { name: "bound" };
    render(<Probe trayKey="tray-capture" />);
    const file = new File([new Uint8Array([1, 2, 3])], "window.png", { type: "image/png" });
    let keys: string[] = [];
    act(() => {
      keys = addAttachmentFiles("tray-capture", [file], bound as never);
    });
    expect(keys).toHaveLength(1);
    expect(made.clients).toEqual([bound]);
    expect(made.started).toBeGreaterThan(0);
    // The mounted composer shows the chip at once.
    expect(latest?.tasks.map((task) => task.file.name)).toEqual(["window.png"]);
    expect(latest?.tasks[0]?.key).toBe(keys[0]);
  });

  it("leaves out files past the tray's limit", () => {
    const files = Array.from(
      { length: MAX_ATTACHMENTS + 2 },
      (_, index) => new File([new Uint8Array([index + 1])], `f-${index}.png`),
    );
    const keys = addAttachmentFiles("tray-full", files, FRONT as never);
    expect(keys).toHaveLength(MAX_ATTACHMENTS);
    // The capture that did not fit is named, not dropped unseen.
    expect(lastToastTitle()).toBe("2 files were not attached");
    expect(addAttachmentFiles("tray-full", [files[0] as File], FRONT as never)).toEqual([]);
    expect(lastToastTitle()).toBe("1 file was not attached");
  });
});

describe("a full tray", () => {
  it("lets a long paste land in the box as text instead of vanishing", () => {
    render(<Probe trayKey="tray-paste" />);
    act(() => {
      latest?.addFiles(someFiles(MAX_ATTACHMENTS));
    });
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
    let attached = true;
    act(() => {
      attached = latest?.addPastedText("x".repeat(3_000)) ?? true;
    });
    // False: the composer lets the paste into the box.
    expect(attached).toBe(false);
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
  });

  it("still attaches a long paste while there is room", () => {
    render(<Probe trayKey="tray-paste-room" />);
    let attached = false;
    act(() => {
      attached = latest?.addPastedText("x".repeat(3_000)) ?? false;
    });
    expect(attached).toBe(true);
    expect(latest?.tasks).toHaveLength(1);
  });

  it("adds what fits from a drop and says how many were left out", () => {
    render(<Probe trayKey="tray-drop" />);
    act(() => {
      latest?.addFiles(someFiles(MAX_ATTACHMENTS - 1));
    });
    expect(toasts.pushToast).not.toHaveBeenCalled();
    let added = 0;
    act(() => {
      added = latest?.addFiles(someFiles(3, "drop")) ?? 0;
    });
    expect(added).toBe(1);
    expect(latest?.tasks).toHaveLength(MAX_ATTACHMENTS);
    expect(lastToastTitle()).toBe("2 files were not attached");
  });
});

describe("attachments off", () => {
  it("lets a long paste land in the box", () => {
    render(<Probe trayKey="tray-off" enabled={false} />);
    expect(latest?.addPastedText("x".repeat(3_000))).toBe(false);
  });

  it("takes files out of reach where they can wait, and keeps a long paste as text", () => {
    render(<Composer enabled={false} accepts />);
    expect(latest?.accepts).toBe(true);
    act(() => {
      latest?.addFiles(someFiles(1));
    });
    expect(latest?.tasks).toHaveLength(1);
    expect(made.started).toBe(0);
    expect(latest?.sendBlockedReason).toBe("Files wait");
    expect(latest?.addPastedText("x".repeat(3_000))).toBe(false);
  });

  it("says why the picker stays shut while a queued message is edited", () => {
    render(<Composer enabled accepts={false} />);
    latest?.openPicker();
    expect(lastToastTitle()).toBe("Not during an edit");
    // Not even a long paste becomes a file of the draft.
    expect(latest?.addPastedText("x".repeat(3_000))).toBe(false);
    expect(latest?.tasks).toHaveLength(0);
  });

  it("never gives one thread's files to the next, from the input or the camera", async () => {
    const view = render(<Picker trayKey="tray-from" />);
    const input = screen.getByLabelText<HTMLInputElement>("picker");
    const click = vi.spyOn(input, "click").mockImplementation(() => undefined);
    await act(async () => latest?.openPicker());
    expect(click).toHaveBeenCalledTimes(1);
    const takenThere = latest?.onPhoto;
    view.rerender(<Picker trayKey="tray-next" />);
    const picked = someFiles(1) as unknown as FileList;
    act(() => latest?.onInputChange(picked));
    act(() => takenThere?.(picked));
    expect(latest?.tasks).toHaveLength(0);
    expect(toasts.pushToast).toHaveBeenCalledTimes(2);
    expect(lastToastTitle()).toContain("weren’t attached");
    // Its own picker still works.
    await act(async () => latest?.openPicker());
    act(() => latest?.onInputChange(picked));
    expect(latest?.tasks).toHaveLength(1);
  });

  it("keeps files picked while the thread gets its real id", async () => {
    const view = render(<Picker trayKey={threadTrayKey("host_a", "local-thread-1")} />);
    const input = screen.getByLabelText<HTMLInputElement>("picker");
    vi.spyOn(input, "click").mockImplementation(() => undefined);
    await act(async () => latest?.openPicker());
    const takenThere = latest?.onPhoto;
    act(() => moveLocalThreadDraft("host_a", "local-thread-1", "th_real"));
    view.rerender(<Picker trayKey={threadTrayKey("host_a", "th_real")} />);
    act(() => latest?.onInputChange(someFiles(1) as unknown as FileList));
    act(() => takenThere?.(someFiles(1, "photo") as unknown as FileList));
    expect(latest?.tasks.map((task) => task.file.name)).toEqual(["f-0.png", "photo-0.png"]);
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });

  it("holds the page until a waiting file is stored", async () => {
    render(<Composer enabled={false} accepts />);
    act(() => {
      latest?.addFiles(someFiles(1));
    });
    expect(isBusy()).toBe(true);
    await waitFor(() => expect(isBusy()).toBe(false));
  });

  it("goes on holding the page when storage refuses the waiting file", async () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    try {
      render(<Composer enabled={false} accepts />);
      act(() => {
        latest?.addFiles(someFiles(1));
      });
      await waitFor(() => expect(setItem).toHaveBeenCalled());
      expect(isBusy()).toBe(true);
    } finally {
      setItem.mockRestore();
    }
  });

  it("holds the page while a file too large to store waits", () => {
    const view = render(<Composer enabled={false} accepts />);
    const large = new File([new Uint8Array(800 * 1024)], "large.bin");
    act(() => {
      latest?.addFiles([large]);
    });
    expect(isBusy()).toBe(true);
    act(() => latest?.remove(latest.tasks[0]?.key ?? ""));
    expect(isBusy()).toBe(false);
    view.unmount();
  });

  it("keeps what a picker opened earlier brings, and says where it went", () => {
    late.mockReset();
    const view = render(<Composer enabled accepts />);
    const picked = someFiles(1) as unknown as FileList;
    act(() => latest?.onInputChange(picked));
    expect(late).not.toHaveBeenCalled();
    view.rerender(<Composer enabled accepts={false} />);
    act(() => latest?.onInputChange(picked));
    expect(latest?.tasks).toHaveLength(2);
    expect(late).toHaveBeenCalledTimes(1);
  });
});

describe("files that cannot be sent beside ones that can", () => {
  const key = threadTrayKey("host_a", "thread_intake");
  const empty = () => new File([], "empty.png");
  const large = () => {
    const file = new File(["x"], "large.bin");
    Object.defineProperty(file, "size", { value: 50 * 1024 * 1024 + 1 });
    return file;
  };
  const names = () => latest?.tasks.map((task) => task.file.name).slice(MAX_ATTACHMENTS - 1);

  it.each(["the composer", "a capture"])("never take the last place, added by %s", (from) => {
    render(<Probe trayKey={key} />);
    act(() => {
      latest?.addFiles(someFiles(MAX_ATTACHMENTS - 1));
    });
    const before = made.clients.length;
    const files = [empty(), large(), ...someFiles(2, "good")];
    act(() => {
      if (from === "a capture") addAttachmentFiles(key, files, FRONT as never);
      else latest?.addFiles(files);
    });
    expect(names()).toEqual(["good-0.png"]);
    expect(made.clients.length).toBe(before + 1);
    // Two are named with their reason, and one was over the limit.
    const titles = toasts.pushToast.mock.calls.map(([toast]) => (toast as { title: string }).title);
    expect(titles).toHaveLength(3);
    expect(titles[0]).toContain("empty.png");
    expect(titles[1]).toContain("large.bin");
  });

  it("say why on a chip while there is room, in the order they were picked", () => {
    render(<Probe trayKey={key} />);
    act(() => {
      latest?.addFiles([empty(), ...someFiles(1, "good")]);
    });
    expect(latest?.tasks.map((task) => task.file.name)).toEqual(["empty.png", "good-0.png"]);
    expect(latest?.tasks[0]?.failure).toEqual({ kind: "empty" });
    expect(toasts.pushToast).not.toHaveBeenCalled();
  });
});
