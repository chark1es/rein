// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { FormulaView, katexLoader } from "./MathMarkdownBlock";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i += 1) {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }
}

describe("KaTeX loading", () => {
  it("keeps the formula's source when KaTeX fails, and asks again next time", async () => {
    const real = katexLoader.load;
    const load = vi
      .spyOn(katexLoader, "load")
      .mockRejectedValueOnce(new TypeError("Failed to fetch dynamically imported module"))
      .mockImplementation(real);
    const formula = { tex: "x^2", source: "$x^2$", display: false };

    const first = render(<FormulaView formula={formula} />);
    await flush();
    expect(first.container.textContent).toBe("$x^2$");
    expect(first.container.querySelector(".katex")).toBeNull();
    first.unmount();

    // A rejected load is not kept: the next formula fetches KaTeX again.
    const second = render(<FormulaView formula={formula} />);
    for (let i = 0; i < 40 && !second.container.querySelector(".katex"); i += 1) await flush();
    expect(load).toHaveBeenCalledTimes(2);
    expect(second.container.querySelector(".katex")).not.toBeNull();
  });
});
