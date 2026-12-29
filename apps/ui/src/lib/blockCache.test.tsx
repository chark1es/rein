import { beforeEach, describe, expect, it, vi } from "vitest";
import { BLOCK_CACHE_CHARS, blockCacheSize, clearBlockCache, keptBlock } from "./blockCache";

beforeEach(clearBlockCache);

describe("keptBlock", () => {
  it("renders a block once, and one of another kind on its own", () => {
    const render = vi.fn(() => <p>text</p>);
    const first = keptBlock("thread", "text", render);
    expect(keptBlock("thread", "text", render)).toBe(first);
    expect(render).toHaveBeenCalledTimes(1);
    keptBlock("plain", "text", render);
    expect(render).toHaveBeenCalledTimes(2);
  });

  it("stays within its budget, dropping what was used longest ago", () => {
    const block = (index: number) => `${index}:`.padEnd(BLOCK_CACHE_CHARS / 10, "x");
    const render = vi.fn(() => <p />);
    for (let index = 0; index < 9; index += 1) keptBlock("thread", block(index), render);
    // Used again, so the next one goes instead.
    keptBlock("thread", block(0), render);
    for (let index = 9; index < 12; index += 1) keptBlock("thread", block(index), render);
    expect(blockCacheSize().chars).toBeLessThanOrEqual(BLOCK_CACHE_CHARS);
    render.mockClear();
    keptBlock("thread", block(0), render);
    expect(render).not.toHaveBeenCalled();
    keptBlock("thread", block(1), render);
    expect(render).toHaveBeenCalledTimes(1);
  });

  it("does not keep a block larger than the whole budget", () => {
    keptBlock("thread", "small", () => <p />);
    keptBlock("thread", "x".repeat(BLOCK_CACHE_CHARS), () => <p />);
    expect(blockCacheSize().entries).toBe(1);
  });
});
