// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { blobatar } from "blobatar";
import { afterEach, describe, expect, it } from "vitest";
import { machineSeed } from "@/lib/entities";
import { MACHINE_COLORS } from "@/lib/theme/machineColors";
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
});
