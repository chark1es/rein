// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { LocalSpeechModel, LocalSpeechView } from "@/gen";
import { clientProto, ReinRequestError } from "@/lib/client/errors";
import { ensureNamespaces } from "@/lib/i18n";

const mocks = vi.hoisted(() => ({
  request: vi.fn(),
  owner: "original",
  app: { connection: { status: "online" }, focus: null as string | null },
}));

vi.mock("@/lib/store/pageOwner", () => ({ frontOwner: () => mocks.owner }));

vi.mock("@/lib/store/appStore", () => ({
  getClient: () => ({ request: mocks.request }),
  useApp: (selector: (state: typeof mocks.app) => unknown) => selector(mocks.app),
}));

import { LocalSpeechGroup } from "./LocalSpeechGroup";
import { hostCanTranscribe, refreshLocalSpeech, resetLocalSpeechForTests } from "./store";

await ensureNamespaces(["settings"]);

const MIB = 1024 * 1024;

function model(id: string, next: Partial<LocalSpeechModel> = {}): LocalSpeechModel {
  return {
    id,
    name: id.toUpperCase(),
    license: "MIT",
    source: "https://example.com",
    languages: ["en", "ja"],
    picks_language: true,
    size_bytes: 100 * MIB,
    download_bytes: 150 * MIB,
    state: "absent",
    ...next,
  };
}

const ready = { state: "ready", download_bytes: 0 } as const;

function view(next: Partial<LocalSpeechView> = {}): LocalSpeechView {
  return {
    supported: true,
    models: [model("small"), model("large")],
    selected: null,
    language: null,
    download: null,
    failure: null,
    ...next,
  };
}

/** What the computer answers; a test changes it as the computer would. */
let answer: LocalSpeechView;

function sent(): unknown[] {
  return mocks.request.mock.calls
    .map(([body]) => (body as { request: { type: string } }).request)
    .filter((request) => request.type !== "status");
}

async function show(next: LocalSpeechView): Promise<void> {
  answer = next;
  render(<LocalSpeechGroup />);
  await screen.findByRole("heading", { level: 2 });
}

beforeEach(() => {
  mocks.owner = "original";
  mocks.request.mockReset();
  mocks.request.mockImplementation(async () => ({ type: "local_speech", view: answer }));
  resetLocalSpeechForTests();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("LocalSpeechGroup", () => {
  it("only reads until Download is pressed, and names the size on it", async () => {
    await show(view());
    expect(sent()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Download SMALL (150.0 MiB)" }));
    await waitFor(() => expect(sent()).toEqual([{ type: "download", model_id: "small" }]));
  });

  it("follows a download, blocks a second one and cancels it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const download = { model_id: "small", received_bytes: 50 * MIB, total_bytes: 200 * MIB };
    await show(view({ download }));
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("25");
    expect(
      (screen.getByRole("button", { name: /^Download LARGE/ }) as HTMLButtonElement).disabled,
    ).toBe(true);

    answer = view({ download: { ...download, received_bytes: 100 * MIB } });
    await act(() => vi.advanceTimersByTimeAsync(1100));
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("50");

    answer = view();
    fireEvent.click(screen.getByRole("button", { name: "Cancel downloading SMALL" }));
    await waitFor(() => expect(screen.queryByRole("progressbar")).toBeNull());
    expect(sent()).toEqual([{ type: "cancel_download" }]);
  });

  it("offers to resume or remove just the bytes saved after a cancellation", async () => {
    await show(view({ models: [model("small", { partial_bytes: 15 * MIB }), model("large")] }));
    expect(screen.getByText("15.0 MiB saved on this host.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Resume downloading SMALL" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove LARGE" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Remove SMALL" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("15.0 MiB");
    expect(dialog.textContent).not.toContain("100.0 MiB");
    expect(sent()).toEqual([]);
    answer = view();
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Remove SMALL" })).toBeNull());
    expect(sent()).toEqual([{ type: "remove_partial", model_id: "small" }]);
  });

  it("says why a download failed and offers it again", async () => {
    await show(view({ failure: { model_id: "small", message: "it failed its check" } }));
    expect(screen.getByRole("alert").textContent).toContain("it failed its check");
    expect(screen.getByRole("button", { name: /^Download SMALL/ })).toBeTruthy();
  });

  it("uses a downloaded model only once it is picked", async () => {
    await show(view({ models: [model("small", ready)] }));
    fireEvent.click(screen.getByRole("button", { name: "Use SMALL for dictation" }));
    await waitFor(() =>
      expect(sent()).toEqual([{ type: "configure", model_id: "small", language: null }]),
    );
  });

  it("asks before it removes a model, and says where recordings go then", async () => {
    await show(view({ models: [model("small", ready)], selected: "small" }));
    fireEvent.click(screen.getByRole("button", { name: "Remove SMALL" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("100.0 MiB");
    expect(dialog.textContent).toContain("Dictation pauses");
    expect(sent()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(sent()).toEqual([{ type: "remove", model_id: "small" }]));
  });

  it("dismisses removal when another computer takes over the same address", async () => {
    answer = view({ models: [model("small", ready)] });
    const group = render(<LocalSpeechGroup />);
    fireEvent.click(await screen.findByRole("button", { name: "Remove SMALL" }));
    await screen.findByRole("alertdialog");
    mocks.owner = "replacement";
    group.rerender(<LocalSpeechGroup />);
    await screen.findByRole("button", { name: "Remove SMALL" });
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(sent()).toEqual([]);
  });

  it("checks the removal owner again before the next render", async () => {
    await show(view({ models: [model("small", ready)] }));
    fireEvent.click(screen.getByRole("button", { name: "Remove SMALL" }));
    const confirm = await screen.findByRole("button", { name: "Remove" });
    mocks.owner = "replacement";
    fireEvent.click(confirm);
    expect(sent()).toEqual([]);
  });

  it("requires a new choice when the saved local choice cannot be read", async () => {
    await show(view({ choice_required: true }));
    expect(hostCanTranscribe(answer, true)).toBe(false);
    expect(screen.getByRole("alert").textContent).toContain("Dictation paused");
    expect(sent()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Use the generator" }));
    await waitFor(() =>
      expect(sent()).toEqual([{ type: "configure", model_id: null, language: null }]),
    );
  });

  it("stays hidden for a daemon without local speech", async () => {
    mocks.request.mockRejectedValue(
      new ReinRequestError(clientProto("unsupported", "localSpeechUnsupported")),
    );
    const { container } = render(<LocalSpeechGroup />);
    await act(() => refreshLocalSpeech());
    expect(container.textContent).toBe("");
  });
});

describe("hostCanTranscribe", () => {
  it("lets a picked model decide alone", () => {
    expect(hostCanTranscribe(null, true)).toBe(true);
    expect(hostCanTranscribe(view(), false)).toBe(false);
    const picked = view({ models: [model("small", ready)], selected: "small" });
    expect(hostCanTranscribe(picked, false)).toBe(true);
    // It cannot run any more: a service must not get the audio instead.
    expect(hostCanTranscribe(view({ selected: "small" }), true)).toBe(false);
  });
});
