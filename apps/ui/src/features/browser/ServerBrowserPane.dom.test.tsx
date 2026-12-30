// @vitest-environment jsdom

/** The Browser tab showing the computer's own browser, and its settings (ADR-283). */

import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  ServerBrowserProfile,
  ServerBrowserRequest,
  ServerBrowserTab,
  ServerBrowserView,
  ThreadSummary,
} from "@/gen";

const fake = vi.hoisted(() => ({
  view: null as unknown,
  act: null as unknown as ReturnType<typeof vi.fn>,
}));

vi.mock("./serverBrowser", () => ({
  useServerBrowser: () => ({ view: fake.view, act: fake.act, error: null }),
  useServerTab: () => ({
    status: "live",
    url: "blob:1",
    seq: 1,
    ended: null,
    error: null,
    drew: () => undefined,
  }),
}));
vi.mock("@/features/devices/deviceStream", () => ({ usePageVisible: () => true }));
vi.mock("@/lib/browserLinks", () => ({
  onLocalLink: () => () => undefined,
  takeLocalLink: () => null,
}));

import { ensureNamespaces } from "@/lib/i18n";
import { ServerBrowserPane } from "./ServerBrowserPane";
import { ServerBrowserSettings } from "./ServerBrowserSettings";
import type { ServerBrowser } from "./serverBrowser";

await ensureNamespaces(["browser"]);

const thread = { thread_id: "t1", harness: "codex", host: "box" } as unknown as ThreadSummary;

const tab = (more: Partial<ServerBrowserTab>): ServerBrowserTab => ({
  id: "a",
  thread_id: "t1",
  owner: "agent",
  control: "agent",
  url: "https://example.com/",
  title: "Example",
  loading: false,
  width: 1280,
  height: 800,
  recording: false,
  ...more,
});

const work: ServerBrowserProfile = {
  id: "bp_1",
  name: "Work",
  prefs: { appearance: "system" },
  agents: false,
  created_at: "2026-12-26T00:00:00Z",
};

const view = (more: Partial<ServerBrowserView> = {}): ServerBrowserView => ({
  revision: 1,
  state: "ready",
  program: "chromium",
  recorder: true,
  profiles: [work],
  tabs: [],
  control: true,
  editable: true,
  ...more,
});

let open: ReturnType<typeof vi.fn>;
const asked = () => fake.act.mock.calls.map(([request]) => request as ServerBrowserRequest);

function pane(shown: ServerBrowserView) {
  const browser = {
    view: shown,
    act: fake.act,
    open,
    error: null,
    clearError: () => undefined,
  } as unknown as ServerBrowser;
  return render(
    <ServerBrowserPane thread={thread} computer="box" view={shown} browser={browser} />,
  );
}

beforeEach(() => {
  fake.act = vi.fn(async () => true);
  open = vi.fn(async () => tab({ id: "new", owner: "person", control: "person" }));
});
afterEach(cleanup);

describe("the browser on the thread's computer", () => {
  it("shows only this thread's tabs, and an agent's is used only once taken", () => {
    const shown = view({
      tabs: [tab({}), tab({ id: "b", thread_id: "t2", title: "Another thread's" })],
    });
    pane(shown);
    expect(screen.queryByText("Another thread's")).toBeNull();
    const field = screen.getByLabelText(/Type in the page/) as HTMLTextAreaElement;
    expect(field.readOnly).toBe(true);
    fireEvent.keyDown(field, { key: "Enter" });
    expect(asked()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Take control" }));
    expect(asked()).toEqual([{ type: "control", tab: "a", take: true }]);
  });

  it("sends what is typed and keeps none of it here", () => {
    pane(view({ tabs: [tab({ owner: "person", control: "person", profile: "bp_1" })] }));
    const field = screen.getByLabelText(/Type in the page/) as HTMLTextAreaElement;
    fireEvent.input(field, { target: { value: "hunter2" } });
    expect(field.value).toBe("");
    fireEvent.keyDown(field, { key: "Enter" });
    // The browser's own paste puts the text in the field.
    fireEvent.keyDown(field, { key: "v", ctrlKey: true });
    fireEvent.keyDown(field, { key: "a", metaKey: true });
    expect(asked()).toEqual([
      { type: "input", tab: "a", input: { type: "text", text: "hunter2" } },
      { type: "input", tab: "a", input: { type: "key", key: "Enter", modifiers: [] } },
      { type: "input", tab: "a", input: { type: "key", key: "a", modifiers: ["control"] } },
    ]);
    expect(screen.getByText(/In the profile Work/)).toBeTruthy();
  });

  it("opens an address in a private tab unless a profile is chosen", () => {
    pane(view());
    const address = screen.getByLabelText("Address");
    fireEvent.change(address, { target: { value: "example.com" } });
    fireEvent.submit(address);
    expect(open).toHaveBeenCalledWith({ thread_id: "t1", url: "https://example.com/" });
  });

  it("does not open an address with the Enter that confirms a word", () => {
    pane(view());
    const address = screen.getByLabelText("Address");
    // The browser sends the form for an Enter nobody took.
    expect(fireEvent.keyDown(address, { key: "Enter", isComposing: true })).toBe(false);
    expect(fireEvent.keyDown(address, { key: "Enter", keyCode: 229 })).toBe(false);
    expect(fireEvent.keyDown(address, { key: "Enter", keyCode: 13 })).toBe(true);
  });

  it("says why a device without terminal access sees nothing", () => {
    pane(view({ control: false }));
    expect(screen.getByText("This device can't see the browser")).toBeTruthy();
  });
});

describe("Settings → Labs → Browser on this computer", () => {
  it("shows nothing for a computer that has no such thing", () => {
    fake.view = null;
    expect(render(<ServerBrowserSettings />).container.innerHTML).toBe("");
  });

  it("is off with no profiles shown until it is turned on", () => {
    fake.view = view({ state: "off" });
    render(<ServerBrowserSettings />);
    expect(screen.queryByText("Work")).toBeNull();
    fireEvent.click(screen.getByRole("switch", { name: "Browser on this computer" }));
    expect(asked()).toEqual([{ type: "set_enabled", enabled: true }]);
  });

  it("makes a profile from a name and preferences, with nowhere to put a cookie", async () => {
    fake.view = view({ profiles: [] });
    render(<ServerBrowserSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Add a profile" }));
    const names = screen.getAllByRole("textbox").map((field) => field.getAttribute("aria-label"));
    expect(names).toEqual(["Name", "Language", "Time zone", "Home page"]);
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: " Work " } });
    fireEvent.change(screen.getByLabelText("Language"), { target: { value: "de-DE" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await vi.waitFor(() =>
      expect(asked()).toEqual([
        {
          type: "create_profile",
          name: "Work",
          prefs: { appearance: "system", language: "de-DE" },
        },
      ]),
    );
  });

  it("lets agents in one profile at a time, and asks before it deletes one", () => {
    fake.view = view();
    render(<ServerBrowserSettings />);
    fireEvent.click(screen.getByRole("switch", { name: "Agents can use the profile Work" }));
    expect(asked()).toEqual([
      { type: "update_profile", id: "bp_1", name: "Work", prefs: work.prefs, agents: true },
    ]);
    fireEvent.click(screen.getByRole("button", { name: "Delete the profile Work" }));
    expect(asked()).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(asked().at(-1)).toEqual({ type: "delete_profile", id: "bp_1" });
  });
});

describe("a profile's preferences file", () => {
  const kept: ServerBrowserProfile = {
    ...work,
    prefs: { appearance: "light", language: "en-GB", home_page: "https://example.com/" },
    agents: true,
  };
  const good = {
    format: "rein.server-browser-preferences",
    version: 1,
    appearance: "dark",
    language: null,
    time_zone: "Europe/Berlin",
  };
  const show = (more: Partial<ServerBrowserView> = {}) => {
    fake.view = view({ profiles: [kept], ...more });
    render(<ServerBrowserSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Preferences file of the profile Work" }));
  };
  const pick = (value: unknown) => {
    const text = JSON.stringify(value);
    const file = new File([text], "prefs.json", { type: "application/json" });
    Object.defineProperty(file, "text", { value: async () => text });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    fireEvent.change(input, { target: { files: [file] } });
  };

  it("previews a file, saves it only once confirmed, and leaves the rest alone", async () => {
    show();
    pick(good);
    await screen.findByText(/Import these preferences into Work\?/);
    expect(screen.getByRole("row", { name: "Appearance of pages Light Dark" })).toBeTruthy();
    expect(screen.getByRole("row", { name: "Language en-GB The computer's own" })).toBeTruthy();
    expect(asked()).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Import preferences" }));
    await vi.waitFor(() =>
      expect(asked()).toEqual([
        {
          type: "import_profile_prefs",
          id: "bp_1",
          appearance: "dark",
          language: null,
          time_zone: "Europe/Berlin",
        },
      ]),
    );
    await vi.waitFor(() => expect(screen.queryByRole("table")).toBeNull());
  });

  it("changes nothing when the import is cancelled", async () => {
    show();
    pick(good);
    await screen.findByText(/Import these preferences into Work\?/);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("button", { name: "Import preferences" })).toBeNull();
    expect(asked()).toEqual([]);
  });

  it("keeps the preview when the computer refuses the preferences", async () => {
    fake.act = vi.fn(async () => false);
    show();
    pick({ ...good, time_zone: "Mars/Base" });
    fireEvent.click(await screen.findByRole("button", { name: "Import preferences" }));
    await vi.waitFor(() => expect(asked()).toHaveLength(1));
    expect(await screen.findByText("Mars/Base")).toBeTruthy();
  });

  it("refuses a file with anything else in it, without repeating what it said", async () => {
    show();
    pick({ ...good, cookies: "hunter2" });
    expect((await screen.findByRole("alert")).textContent).toMatch(/more in it than appearance/);
    expect(document.body.textContent).not.toMatch(/hunter2/);
    expect(screen.queryByRole("button", { name: "Import preferences" })).toBeNull();
    expect(asked()).toEqual([]);
  });

  it("offers no import for preferences the profile already has", async () => {
    show();
    pick({ ...good, appearance: "light", language: "en-GB", time_zone: null });
    expect(await screen.findByText(/Work already has these preferences/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Import preferences" })).toBeNull();
  });

  it("lets a device that cannot change profiles export but not import", () => {
    show({ editable: false });
    const button = (name: string) => screen.getByRole("button", { name }) as HTMLButtonElement;
    expect(button("Export").disabled).toBe(false);
    expect(button("Import from a file…").disabled).toBe(true);
  });
});
