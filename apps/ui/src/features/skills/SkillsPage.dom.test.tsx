// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";

import { getState, store } from "@/lib/store/appStore";
import { expectSkeletonLoad } from "@/test/loading";
import { installPopupStubs } from "@/test/popups";
import { SkillsPage } from "./SkillsPage";
import { resetSkillsStore, setSkillsRequesterForTests } from "./store";

beforeAll(() => {
  installPopupStubs();
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    }),
  });
});

beforeEach(() => {
  resetSkillsStore();
  store.setState({ ...getState(), localHostId: "atlas" });
});

afterEach(() => {
  cleanup();
  setSkillsRequesterForTests(null);
});

describe("the Skills page while the registry is read", () => {
  it("draws the summary and the list as placeholders, with no words", async () => {
    // Nothing answers: the first read stays out.
    setSkillsRequesterForTests(() => new Promise<never>(() => undefined));
    await act(async () => {
      render(<SkillsPage />);
    });
    const main = screen.getByRole("main", { name: "Skills" });
    await expectSkeletonLoad("Loading skills", main);
    // The summary under the heading is a bar that waits like the list does.
    expect(main.querySelector("h1 + .q-muted .q-skel-wait [data-slot='skeleton']")).not.toBeNull();
  });
});
