// @vitest-environment jsdom

import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Attachment } from "@/gen";
import { ensureNamespaces } from "@/lib/i18n";
import {
  clearAttachmentDrafts,
  discardAttachmentDrafts,
  HYDRATED_KEYS_MAX,
  trayMemorySizes,
  useAttachmentDrafts,
} from "./use-attachments";

await ensureNamespaces(["composer"]);

const picker = vi.hoisted(() => ({ answer: null as null | ((files: File[]) => void) }));

vi.mock("./picker", () => ({
  // A native dialog that answers whenever the test says.
  pickWithDesktop: () =>
    new Promise<File[]>((resolve) => {
      picker.answer = resolve;
    }),
}));

vi.mock("@/lib/store/appStore", () => ({
  // Restored attachments are already committed, so no upload ever starts.
  getClient: () => ({ onBinary: () => () => undefined }),
}));

let latest: ReturnType<typeof useAttachmentDrafts> | undefined;

function Probe({ threadId }: { threadId: string }) {
  latest = useAttachmentDrafts(threadId, { enabled: true, disabledReason: null });
  return null;
}

function attachment(index: number): Attachment {
  return {
    id: `${index}`.padStart(64, "a"),
    name: `note-${index}.txt`,
    mime: "text/plain",
    size: 12,
    local_path: `/tmp/note-${index}.txt`,
  };
}

afterEach(() => {
  cleanup();
  latest = undefined;
});

describe("restoring a rewound prompt's attachments", () => {
  it("keeps every restored attachment and asks before sending past the limit", () => {
    render(<Probe threadId="thread_restore_limit" />);
    act(() => {
      latest?.restore(Array.from({ length: 10 }, (_, index) => attachment(index)));
    });
    expect(latest?.tasks).toHaveLength(10);
    expect(latest?.blockedReason).toBeNull();

    act(() => {
      latest?.restore([attachment(10)]);
    });
    expect(latest?.tasks).toHaveLength(11);
    expect(latest?.tasks.at(-1)?.restored?.name).toBe("note-10.txt");
    expect(latest?.blockedReason).toBe(
      "A message can carry 10 attachments. Remove 1 before sending.",
    );
  });
});

const TRAY_A = "new-thread:host_a/code/api";
const TRAY_B = "new-thread:host_b/code/api";

describe("separate trays", () => {
  it("keeps each key's uploads apart and empties only the trays asked for", () => {
    const view = render(<Probe threadId={TRAY_A} />);
    act(() => {
      latest?.restore([attachment(1)]);
    });
    view.rerender(<Probe threadId={TRAY_B} />);
    expect(latest?.tasks).toHaveLength(0);
    act(() => {
      latest?.restore([attachment(2)]);
    });

    act(() => {
      clearAttachmentDrafts((key) => key === TRAY_A);
    });
    // The tray on screen kept its file and was not touched.
    expect(latest?.tasks).toHaveLength(1);
    view.rerender(<Probe threadId={TRAY_A} />);
    expect(latest?.tasks).toHaveLength(0);

    act(() => {
      clearAttachmentDrafts((key) => key.startsWith("new-thread:"));
    });
    view.rerender(<Probe threadId={TRAY_B} />);
    expect(latest?.tasks).toHaveLength(0);
  });

  it("drops a picker answer that arrives after its tray changed", async () => {
    const view = render(<Probe threadId="new-thread:host_a/slot" />);
    act(() => {
      latest?.openPicker();
    });
    // The draft moves to another host before the dialog answers.
    view.rerender(<Probe threadId="new-thread:host_b/slot" />);
    await act(async () => {
      picker.answer?.([new File(["x"], "late.txt", { type: "text/plain" })]);
    });
    expect(latest?.tasks).toHaveLength(0);
    view.rerender(<Probe threadId="new-thread:host_a/slot" />);
    expect(latest?.tasks).toHaveLength(0);
  });
});

describe("tray memory", () => {
  it("holds no entry for a tray once it is empty", () => {
    render(<Probe threadId="thread_tray_empty" />);
    act(() => {
      latest?.restore([attachment(1)]);
    });
    const held = trayMemorySizes().trays;
    const key = latest?.tasks[0]?.key;
    act(() => discardAttachmentDrafts("thread_tray_empty", key ? [key] : []));
    expect(trayMemorySizes().trays).toBe(held - 1);
  });

  it("remembers a bounded number of trays it looked up and found empty", () => {
    const view = render(<Probe threadId="thread_visit_0" />);
    for (let index = 1; index < HYDRATED_KEYS_MAX * 2; index += 1) {
      view.rerender(<Probe threadId={`thread_visit_${index}`} />);
    }
    expect(trayMemorySizes().hydrated).toBeLessThanOrEqual(HYDRATED_KEYS_MAX);
  });
});
