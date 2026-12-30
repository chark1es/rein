// @vitest-environment jsdom
import {
  act,
  cleanup,
  createEvent,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { drafts } from "@/lib/drafts";
import { ensureNamespaces } from "@/lib/i18n";
import { ownedHost } from "@/lib/keptHost";
import { pushStash, readStashes, stashKey } from "@/lib/promptStash";
import { approvalDrafts, formDrafts, queuedEdits } from "@/lib/sideDrafts";
import { getState, store } from "@/lib/store/appStore";
import { createKeptWork, resetKeptWorkForTests } from "@/lib/store/cache/keptWork";
import { noteKeptComputer } from "@/lib/store/keptComputers";
import {
  endRefusals,
  noteAccepted,
  noteLeft,
  noteRefusal,
  noteReplaced,
  REFUSED_KEEP_MS,
} from "@/lib/store/refusals";
import { pushToast } from "@/lib/toast";
import { fakeIndexedDb } from "@/test/indexedDb";
import { installPopupStubs } from "@/test/popups";
import { reachDaemon } from "@/test/workOwner";
import { HiddenComputers } from "./HiddenComputers";

vi.mock("@/lib/toast", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/toast")>()),
  pushToast: vi.fn(),
}));
const signOut = vi.hoisted(() => ({ at: null as number | null }));
vi.mock("@/lib/store/cache/instance", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/store/cache/instance")>()),
  hereSince: () => signOut.at,
}));

const ORION = "machine:m_orion";
const about = { name: "orion", host: "host_orion" };
const initial = getState();

beforeAll(async () => {
  installPopupStubs();
  await ensureNamespaces(["shell", "common", "sidebar"]);
});
beforeEach(() => {
  // orion is kept connected behind the computer in front.
  store.setState({
    ...initial,
    focus: "local",
    elsewhere: { [ORION]: { connection: { status: "offline" }, logs: {}, localHostId: null } },
  } as never);
});
afterEach(async () => {
  cleanup();
  signOut.at = null;
  vi.unstubAllGlobals();
  // Work an earlier test kept is offered beside the next one's words.
  await resetKeptWorkForTests();
  endRefusals(() => true);
  drafts.clearThreadDraft("host_orion", "t_1");
  drafts.flush();
  store.setState(initial);
});

describe("a computer that refuses this device (ADR-297)", () => {
  it("says that its threads are hidden and why, until it accepts this device", () => {
    const { container } = render(<HiddenComputers />);
    expect(container.textContent).toBe("");
    act(() => noteRefusal(ORION, about));
    expect(container.textContent).toContain("orion no longer accepts this device");
    expect(container.textContent).toContain("Its threads are hidden");
    act(() => noteAccepted(ORION));
    expect(container.textContent).toBe("");
  });

  it("offers what was written for it, also once the rest was deleted", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    drafts.writeThreadDraft("host_orion", "t_1", "Use the other API");
    drafts.flush();
    noteRefusal(ORION, about, Date.now() - REFUSED_KEEP_MS);
    const { container } = render(<HiddenComputers />);
    expect(container.textContent).toContain("Its saved threads were deleted after 7 days.");

    fireEvent.click(screen.getByRole("button", { name: "1 unsent" }));
    expect(await screen.findByText("Use the other API")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Copy" }));
    expect(writeText).toHaveBeenCalledWith("Use the other API");
    // Copying keeps it; only Discard throws it away.
    expect(drafts.readThreadDraft("host_orion", "t_1")).toBe("Use the other API");
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByText("Use the other API")).toBeNull());
    expect(drafts.readThreadDraft("host_orion", "t_1")).toBe("");
  });

  it("offers nothing any more once another window ended this one's session", async () => {
    drafts.writeThreadDraft("host_orion", "t_1", "Of the next session");
    drafts.flush();
    noteRefusal(ORION, about);
    const { container } = render(<HiddenComputers />);
    expect(screen.getByRole("button", { name: "1 unsent" })).toBeTruthy();
    const key = "rein.saved.forgotten";
    localStorage.setItem(key, "elsewhere");
    try {
      act(() => void window.dispatchEvent(new StorageEvent("storage", { key })));
      expect(container.textContent).toBe("");
      expect(drafts.readThreadDraft("host_orion", "t_1")).toBe("Of the next session");
    } finally {
      localStorage.removeItem(key);
    }
  });

  it("discards one row for a double click, not the one that moves up under it", async () => {
    drafts.writeThreadDraft("host_orion", "t_1", "The first words");
    drafts.writeThreadDraft("host_orion", "t_2", "The second words");
    drafts.flush();
    noteRefusal(ORION, about);
    render(<HiddenComputers />);
    fireEvent.click(screen.getByRole("button", { name: "2 unsent" }));
    await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(2));
    const tap = (at: number) =>
      act(() => {
        const button = screen.getAllByRole("button", { name: "Discard" })[0] as HTMLElement;
        const where = { pointerId: 8, clientX: 400, clientY: 200, detail: 1 };
        for (const make of [createEvent.pointerDown, createEvent.pointerUp, createEvent.click]) {
          const event = make(button, where);
          Object.defineProperty(event, "timeStamp", { value: at });
          fireEvent(button, event);
        }
      });
    tap(1_000);
    await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(1));
    tap(1_200);
    expect(screen.getAllByRole("listitem")).toHaveLength(1);
    drafts.clearThreadDraft("host_orion", "t_2");
  });

  it("says so when the browser did not copy the words", async () => {
    const writeText = vi.fn(async () => {
      throw new Error("not allowed");
    });
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    vi.mocked(pushToast).mockClear();
    drafts.writeThreadDraft("host_orion", "t_1", "Use the other API");
    drafts.flush();
    noteRefusal(ORION, about);
    render(<HiddenComputers />);
    fireEvent.click(screen.getByRole("button", { name: "1 unsent" }));
    fireEvent.click(await screen.findByRole("button", { name: "Copy" }));
    await waitFor(() =>
      expect(pushToast).toHaveBeenCalledWith(
        expect.objectContaining({ variant: "error", title: "Couldn’t copy" }),
      ),
    );
    // The button does not claim it either.
    expect(screen.getByRole("button", { name: "Copy" })).toBeTruthy();
    expect(drafts.readThreadDraft("host_orion", "t_1")).toBe("Use the other API");
  });

  it("does not offer what somebody wrote before a sign-out, for a computer of that name", async () => {
    drafts.writeThreadDraft("host_orion", "t_1", "Use the other API");
    drafts.flush();
    signOut.at = Date.now() + 1_000;
    noteRefusal(ORION, about);
    const { container } = render(<HiddenComputers />);
    expect(container.textContent).toContain("orion no longer accepts this device");
    expect(screen.queryByRole("button", { name: /unsent/ })).toBeNull();
    // It is only not shown.
    expect(drafts.readThreadDraft("host_orion", "t_1")).toBe("Use the other API");
  });

  it("offers an unsaved edit and an unsent comment, with the file each is about", async () => {
    await resetKeptWorkForTests();
    vi.stubGlobal("indexedDB", fakeIndexedDb().factory);
    const plain = {
      maxChars: 1_000,
      sizeOf: (text: string) => text.length,
      split: (text: string, [about = ""]: readonly string[]) => ({
        about,
        text,
        more: null,
        origin: null,
      }),
      join: ({ text }: { text: string }) => text,
    };
    const edits = createKeptWork<string>("ide-edit", plain);
    const comments = createKeptWork<string>("ide-review", plain);
    const owner = reachDaemon("journal:orion", ORION);
    edits.write(owner, ["src/a.ts"], "let x = 2;");
    comments.write(owner, ["src/b.ts"], "Why not const?");
    await Promise.all([edits.flush(), comments.flush()]);
    noteRefusal(ORION, { name: "orion", host: null });
    render(<HiddenComputers />);
    fireEvent.click(await screen.findByRole("button", { name: "2 unsent" }));
    expect(await screen.findByText("Why not const?")).toBeTruthy();
    expect(screen.getByText(/src\/a\.ts/)).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Discard" })[0] as HTMLElement);
    await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(1));
  });

  it("offers every other kind of words, and discards the one asked for", async () => {
    const answer = ["host_orion", "t_1", "approval_1"];
    const queued = ["host_orion", "t_1"];
    const side = ["side-reply", "host_orion", "t_2"];
    const pull = ["open-pr", "github:repo", "host_orion", "t_1"];
    const stash = stashKey("new-thread", "host_orion", "~/code");
    approvalDrafts.write(answer, {
      answers: [{ picked: ["q1.o1"], text: "The second one" }],
      feedback: "",
    });
    queuedEdits.write(queued, { messageId: "m", originalText: "Do it", text: "Do it twice" });
    formDrafts.write(side, { text: "And the tests?" });
    formDrafts.write(pull, { title: "Fix the race", base: "main" });
    pushStash(stash, { text: "Later: the docs", attachments: [], references: [], at: 1 });
    // Another computer's, and what nobody wrote.
    formDrafts.write(["side-reply", "host_nova", "t_9"], { text: "for nova" });
    approvalDrafts.write(["host_orion", "t_3", "approval_2"], {
      answers: [{ picked: ["q1.o1"], text: "" }],
      feedback: "",
    });
    noteRefusal(ORION, about);
    render(<HiddenComputers />);
    fireEvent.click(await screen.findByRole("button", { name: "5 unsent" }));
    for (const text of ["The second one", "Do it twice", "And the tests?", "Fix the race"]) {
      expect(await screen.findByText(text)).toBeTruthy();
    }
    expect(screen.getByText("Stashed prompt")).toBeTruthy();
    // Every row has the same buttons; what each is about is said with it.
    const [first] = screen.getAllByRole("button", { name: "Discard" });
    const label = document.getElementById(first?.getAttribute("aria-describedby") ?? "");
    expect(label?.textContent).toBe("Answer to a question");

    for (let left = 4; left >= 0; left -= 1) {
      fireEvent.click(screen.getAllByRole("button", { name: "Discard" })[0] as HTMLElement);
      await waitFor(() => expect(screen.queryAllByRole("listitem")).toHaveLength(left));
    }
    expect([approvalDrafts.read(answer), queuedEdits.read(queued)]).toEqual([null, null]);
    expect([formDrafts.read(side), formDrafts.read(pull)]).toEqual([null, null]);
    expect(readStashes(stash)).toEqual([]);
    expect(formDrafts.read(["side-reply", "host_nova", "t_9"])).toEqual({ text: "for nova" });
    formDrafts.write(["side-reply", "host_nova", "t_9"], null);
    approvalDrafts.write(["host_orion", "t_3", "approval_2"], null);
  });

  it("does not read everything again for each letter typed for another computer", async () => {
    const mine = ["side-reply", "host_orion", "t_2"];
    const other = ["side-reply", "host_nova", "t_9"];
    formDrafts.write(mine, { text: "And the tests?" });
    noteRefusal(ORION, about);
    render(<HiddenComputers />);
    await screen.findByRole("button", { name: "1 unsent" });
    const read = vi.spyOn(drafts.slots, "all");
    for (const text of ["f", "fo", "for", "for nova"]) act(() => formDrafts.write(other, { text }));
    expect(read).not.toHaveBeenCalled();
    act(() => formDrafts.write(mine, null));
    await waitFor(() => expect(screen.queryByRole("button", { name: "1 unsent" })).toBeNull());
    expect(read).toHaveBeenCalled();
    read.mockRestore();
    formDrafts.write(other, null);
  });

  it("offers what is kept for that computer, and not for another of the same name", async () => {
    noteKeptComputer([ORION], { way: ORION, name: "orion", hosts: ["host_orion"] });
    const mine = ownedHost("host_orion", ORION);
    drafts.writeNewThreadDraft(mine, "~/code", "for orion");
    drafts.writeNewThreadDraft(ownedHost("host_orion", "machine:m_nova"), "~/code", "for nova");
    drafts.flush();
    noteRefusal(ORION, about);
    render(<HiddenComputers />);
    fireEvent.click(screen.getByRole("button", { name: "1 unsent" }));
    expect(await screen.findByText("for orion")).toBeTruthy();
    expect(screen.queryByText("for nova")).toBeNull();
    window.localStorage.clear();
  });

  it("offers a draft whose pairing was replaced, until that computer is paired again", async () => {
    drafts.writeThreadDraft("host_orion", "t_1", "Use the other API");
    drafts.flush();
    const { container } = render(<HiddenComputers />);
    act(() => noteReplaced("paired:key_a", about));
    expect(container.textContent).toContain("orion was replaced by another pairing");
    // The account's list says nothing about it.
    act(() => noteLeft(() => false));
    fireEvent.click(screen.getByRole("button", { name: "1 unsent" }));
    expect(await screen.findByText(/or pair with orion again/)).toBeTruthy();
    act(() => endRefusals((target) => target === "paired:key_a"));
    expect(container.textContent).toBe("");
  });

  it("names one that left the account only while something for it is unsent", async () => {
    drafts.writeThreadDraft("host_orion", "t_1", "Use the other API");
    drafts.flush();
    store.setState({ ...getState(), elsewhere: {} });
    const { container } = render(<HiddenComputers />);
    const known = { target: ORION, name: "orion", host: "host_orion" };
    act(() => noteLeft((target) => target === ORION, [known]));
    expect(container.textContent).toContain("orion is no longer in your account");
    expect(container.textContent).not.toContain("accepts this device");
    fireEvent.click(screen.getByRole("button", { name: "1 unsent" }));
    expect(await screen.findByText(/or orion is back in your account/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(screen.queryByText("Use the other API")).toBeNull());
    cleanup();
    expect(render(<HiddenComputers />).container.textContent).toBe("");
  });

  it("leaves the reason of the computer in front to the connection notice", () => {
    store.setState({ ...getState(), focus: ORION, elsewhere: {} });
    noteRefusal(ORION, about);
    const { container } = render(<HiddenComputers />);
    expect(container.textContent).toBe("");
  });
});
