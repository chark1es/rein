import { beforeEach, describe, expect, it } from "vitest";

import { threadTrayKey } from "@/features/attachments/persistence";
import { drafts } from "@/lib/drafts";
import {
  type DraftStep,
  followNative,
  forgetDraftEdits,
  MAX_CHARS,
  MAX_STEPS,
  recordEdit,
  stepEdit,
} from "./draftUndo";

const at = (text: string): DraftStep => ({ text, caret: text.length });
const edit = (key: string, before: string, after: string, now = 0) =>
  recordEdit(key, at(before), at(after), now);

/** Every text undo gives back, from `text` down. */
function undoAll(key: string, text: string): string[] {
  const texts: string[] = [];
  for (let step = stepEdit(key, text, "undo"); step; step = stepEdit(key, step.text, "undo")) {
    texts.push(step.text);
  }
  return texts;
}

beforeEach(forgetDraftEdits);

describe("the edits of a draft", () => {
  it("go back and forward, with the caret", () => {
    edit("a", "one two three", "one three", 0);
    edit("a", "one three", "one three four", 5_000);
    expect(stepEdit("a", "one three four", "undo")).toEqual(at("one three"));
    expect(stepEdit("a", "one three", "undo")).toEqual(at("one two three"));
    expect(stepEdit("a", "one two three", "undo")).toBeNull();
    expect(stepEdit("a", "one two three", "redo")?.text).toBe("one three");
  });

  it("make one step of typing without a pause, another after one", () => {
    edit("a", "", "h", 0);
    edit("a", "h", "hi", 100);
    edit("a", "hi", "hi!", 5_000);
    expect(undoAll("a", "hi!")).toEqual(["hi", ""]);
  });

  it("make deleting a step of its own", () => {
    edit("a", "", "h", 0);
    edit("a", "h", "hi", 100);
    edit("a", "hi", "h", 200);
    expect(undoAll("a", "h")).toEqual(["hi", ""]);
  });

  it("belong to one draft, and to the text it holds now", () => {
    edit("a", "words", "other words", 0);
    expect(stepEdit("b", "other words", "undo")).toBeNull();
    // Sent, stashed or written elsewhere: the box holds something else.
    expect(stepEdit("a", "", "undo")).toBeNull();
    edit("a", "", "n", 10);
    expect(undoAll("a", "n")).toEqual([""]);
  });

  it("follow the browser's own undo without losing a step", () => {
    edit("a", "", "one", 0);
    edit("a", "one", "one two three", 5_000);
    // The browser stops at a text between two steps.
    followNative("a", "one two three", at("one two"), "undo");
    expect(stepEdit("a", "one two", "redo")?.text).toBe("one two three");
    expect(undoAll("a", "one two three")).toEqual(["one two", "one", ""]);
  });

  it("are bounded in number and in size", () => {
    let text = "";
    for (let index = 0; index < MAX_STEPS * 2; index += 1) {
      edit("a", text, `${text}xx`, index * 5_000);
      text += "xx";
    }
    expect(undoAll("a", text).length).toBeLessThan(MAX_STEPS);

    const long = "y".repeat(MAX_CHARS / 2);
    edit("b", "", long);
    edit("b", long, `${long}22`);
    edit("b", `${long}22`, `${long}4444`);
    expect(undoAll("b", `${long}4444`)).toHaveLength(0);
  });

  it("stay bounded while the browser undoes further than they go", () => {
    /** How many steps there are around `text`, both ways. */
    const kept = (text: string) => {
      let shown = text;
      const walk = (direction: "undo" | "redo") => {
        let count = 0;
        for (let step = stepEdit("a", shown, direction); step; count += 1) {
          shown = step.text;
          step = stepEdit("a", shown, direction);
        }
        return count;
      };
      walk("undo");
      return walk("redo") + 1;
    };
    edit("a", "start", "end");
    let shown = "end";
    for (let index = 0; index < MAX_STEPS * 2; index += 1) {
      followNative("a", shown, at(`before ${index}`), "undo");
      shown = `before ${index}`;
    }
    expect(kept(shown)).toBeLessThanOrEqual(MAX_STEPS);

    const long = "y".repeat(MAX_CHARS / 2);
    for (const text of [`${long}1`, `${long}2`, `${long}3`]) {
      followNative("a", shown, at(text), "undo");
      shown = text;
    }
    expect(kept(shown)).toBe(1);
  });

  it("follow a new thread to its real id, and go with one that never came to be", () => {
    edit(threadTrayKey("h", "local-thread-1"), "", "words");
    drafts.moveThreadDraft("h", "local-thread-1", "t1");
    expect(stepEdit(threadTrayKey("h", "t1"), "words", "undo")?.text).toBe("");
    drafts.clearThreadDraft("h", "t1");
    expect(stepEdit(threadTrayKey("h", "t1"), "", "redo")).toBeNull();
  });
});
