// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { drafts } from "@/lib/drafts";
import { ensureNamespaces } from "@/lib/i18n";
import { getState, store } from "@/lib/store/appStore";
import { endRefusals, noteAccepted, noteRefusal, REFUSED_KEEP_MS } from "@/lib/store/refusals";
import { installPopupStubs } from "@/test/popups";
import { HiddenComputers } from "./HiddenComputers";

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
afterEach(() => {
  cleanup();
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

  it("leaves the reason of the computer in front to the connection notice", () => {
    store.setState({ ...getState(), focus: ORION, elsewhere: {} });
    noteRefusal(ORION, about);
    const { container } = render(<HiddenComputers />);
    expect(container.textContent).toBe("");
  });
});
