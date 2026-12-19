// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import { parseThreadUrl } from "./mobile";

describe("notification deep links", () => {
  it("opens the thread a tapped alert names", () => {
    const bare = (threadId: string) => ({ threadId, machineId: null });
    expect(parseThreadUrl("rein://thread/th_0192f0")).toEqual(bare("th_0192f0"));
    expect(parseThreadUrl("rein://thread/th_0192f0/")).toEqual(bare("th_0192f0"));
    expect(parseThreadUrl("rein://thread/th%2Fone")).toEqual(bare("th/one"));
    // A widget row names another computer's thread by its scoped id.
    expect(parseThreadUrl("rein://thread/t_1%40%40machine%3Am_laptop")).toEqual(
      bare("t_1@@machine:m_laptop"),
    );
  });

  it("reads the computer a newer alert names (ADR-221)", () => {
    expect(parseThreadUrl("rein://thread/m_laptop/th_one")).toEqual({
      threadId: "th_one",
      machineId: "m_laptop",
    });
    expect(parseThreadUrl("rein://thread/m%2Fx/th%20one/")).toEqual({
      threadId: "th one",
      machineId: "m/x",
    });
    expect(parseThreadUrl("rein://thread/a/b/c")).toBeNull();
    expect(parseThreadUrl("rein://thread/m_laptop/%E0%A4%A")).toBeNull();
  });

  it("names exactly one plain id in each part of a two-part link", () => {
    // A scoped thread id would bring a third computer to the front.
    expect(parseThreadUrl("rein://thread/m_front/t_1%40%40machine%3Am_other")).toBeNull();
    expect(parseThreadUrl("rein://thread/m_front/t_1@@machine:m_other")).toBeNull();
    expect(parseThreadUrl("rein://thread/m%40%40x/t_1")).toBeNull();
    // The bare form keeps carrying a widget row's scoped id, as before, and
    // gains nothing: it still opens through the computer in front.
    expect(parseThreadUrl("rein://thread/t_1%40%40machine%3Am_laptop")).toEqual({
      threadId: "t_1@@machine:m_laptop",
      machineId: null,
    });
  });

  it("leaves pairing and unrelated links alone", () => {
    expect(parseThreadUrl("rein://connect?daemon=ws%3A%2F%2Fx&token=t")).toBeNull();
    expect(parseThreadUrl("rein://thread")).toBeNull();
    expect(parseThreadUrl("https://example.test/thread/th_one")).toBeNull();
    expect(parseThreadUrl("not a url")).toBeNull();
  });
});
