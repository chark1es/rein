// @vitest-environment jsdom

import { describe, expect, it } from "vitest";

import { imagesBesideText, pasteAttachesFiles } from "./paste";

const png = (name = "image.png") => new File(["x"], name, { type: "image/png" });

describe("pasteAttachesFiles", () => {
  it("attaches a screenshot, which has no text beside it", () => {
    expect(pasteAttachesFiles({ files: [png()], text: "", html: "" })).toBe(true);
    expect(pasteAttachesFiles({ files: [png()], text: "\r\n", html: "" })).toBe(true);
  });

  it("takes the text of an Office copy, not the picture of it", () => {
    expect(
      pasteAttachesFiles({
        files: [png()],
        text: "Quarterly plan\r\nShip it",
        html: "<html><body><p>Quarterly plan</p><p>Ship it</p></body></html>",
      }),
    ).toBe(false);
    // Excel cells, with no HTML at all.
    expect(pasteAttachesFiles({ files: [png()], text: "1\t2\r\n3\t4", html: "" })).toBe(false);
    // Copied words with a picture between them are still words.
    expect(
      pasteAttachesFiles({
        files: [png()],
        text: "Look here",
        html: '<p>Look here</p><img src="file:///x.png">',
      }),
    ).toBe(false);
  });

  it("attaches a browser's Copy Image, whose text is the address", () => {
    expect(
      pasteAttachesFiles({
        files: [png()],
        text: "https://example.com/a.png",
        html: '<meta charset="utf-8"><img src="https://example.com/a.png">',
      }),
    ).toBe(true);
  });

  it("attaches files copied in a file manager, whose text is their names", () => {
    expect(
      pasteAttachesFiles({
        files: [png("one.png"), png("two.png")],
        text: "one.png\ntwo.png",
        html: "",
      }),
    ).toBe(true);
  });

  it("attaches a file that is no picture of the text", () => {
    const pdf = new File(["x"], "plan.pdf", { type: "application/pdf" });
    expect(pasteAttachesFiles({ files: [pdf], text: "/home/me/plan.pdf", html: "" })).toBe(true);
  });

  it("has nothing to attach without files", () => {
    expect(pasteAttachesFiles({ files: [], text: "", html: "" })).toBe(false);
  });
});

describe("imagesBesideText", () => {
  const chat = '<p>Look at this</p><img src="https://chat.example/a.png">';

  it("takes the picture of a copied chat message, once", () => {
    const [first, second] = [png("a.png"), png("b.png")];
    expect(imagesBesideText({ files: [first, second], html: chat })).toEqual([first]);
  });

  it("leaves out an Office copy's drawing of its own words", () => {
    expect(
      imagesBesideText({ files: [png()], html: "<table><tr><td>1</td></tr></table>" }),
    ).toEqual([]);
    expect(
      imagesBesideText({ files: [png()], html: '<p>Look</p><img src="file:///C:/clip.png">' }),
    ).toEqual([]);
    expect(imagesBesideText({ files: [png()], html: "" })).toEqual([]);
  });

  it("has none when nothing but its address was copied", () => {
    expect(imagesBesideText({ files: [], html: chat })).toEqual([]);
  });
});
