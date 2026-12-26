// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { blobatar } from "blobatar";
import { _posed } from "blobatar/internal";
import { afterEach, describe, expect, it } from "vitest";
import { machineSeed } from "@/lib/entities";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
import { faceCenter } from "./faceCenter";
import { HostFace } from "./HostFace";

afterEach(cleanup);

const paths = (markup: string) => [...markup.matchAll(/ d="([^"]+)"/g)].map((match) => match[1]);

describe("a host's large face", () => {
  it("is the same drawing as its avatar everywhere else", () => {
    // Several shapes: what the library draws may be paths or circles.
    for (const id of ["m-atlas", "m-orion", "kiln", "forge", "z9"]) {
      const { container } = render(<HostFace seed={machineSeed(id)} />);
      const avatar = blobatar(machineSeed(id), { background: false });
      expect(paths(container.innerHTML)).toEqual(paths(avatar));
      expect(container.querySelectorAll("circle").length).toBe(avatar.split("<circle").length - 1);
      cleanup();
    }
  });

  it("wears its computer's colour, and closes its eyes when it does not answer", () => {
    const { container, rerender } = render(<HostFace seed="machine:a" color="moss" />);
    const face = container.querySelector("svg") as SVGSVGElement;
    expect(face.style.getPropertyValue("--face")).toBe(MACHINE_COLORS.moss);
    expect(container.querySelectorAll(".lid")).toHaveLength(0);
    rerender(<HostFace seed="machine:a" color="moss" mood="asleep" />);
    expect(container.querySelectorAll(".lid")).toHaveLength(2);
    expect(face.getAttribute("aria-hidden")).toBe("true");
  });

  it("sits in the middle of its frame however lopsided its shape is", () => {
    // Lines and a circle whose painted middle is not the grid's.
    const marks = [
      { kind: "path", d: "M20 30H60V70L20 70Z", fill: "" },
      { kind: "circle", cx: 70, cy: 50, r: 20, fill: "" },
    ] as const;
    expect(faceCenter(marks)).toEqual({ x: 55, y: 50 });
    // A curve reaches less far than its control points: 15 of these 20.
    expect(faceCenter([{ kind: "path", d: "M0 0C0 20 40 20 40 0Z", fill: "" }])).toEqual({
      x: 20,
      y: 7.5,
    });

    const { container } = render(<HostFace seed={machineSeed("m-atlas")} />);
    const { x, y } = faceCenter(_posed(machineSeed("m-atlas"), { background: false }).marks);
    const [left, top, width, height] = (
      container.querySelector("svg")?.getAttribute("viewBox") ?? ""
    )
      .split(" ")
      .map(Number) as [number, number, number, number];
    expect(left + width / 2).toBeCloseTo(x, 1);
    expect(top + height / 2).toBeCloseTo(y, 1);
  });
});
