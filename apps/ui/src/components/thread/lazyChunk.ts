import { type ComponentType, createElement, type LazyExoticComponent, lazy } from "react";

/** A thread part's code could not be fetched. */
export class ChunkLoadError extends Error {
  constructor(cause: unknown) {
    // i18n-ignore-next-line: a developer-facing error, never shown
    super(cause instanceof Error ? cause.message : "A thread part's code did not load", { cause });
    this.name = "ChunkLoadError";
  }
}

/**
 * A part of the thread view loaded on first use, that can be imported again.
 *
 * React keeps a rejected `lazy()` for good, so one failed fetch would leave
 * the part broken until a reload. Here a failure rejects with
 * `ChunkLoadError` (which `ChunkBoundary` turns into a plain fallback) and
 * `reset` swaps in a fresh import for the next render. Once the code is in,
 * `Component` renders it directly, without suspending. The same technique as
 * the shell's `lazyPane`, without the shell's dependencies.
 */
export type LazyChunk<P> = {
  Component: ComponentType<P>;
  reset: () => void;
};

export function lazyChunk<P>(load: () => Promise<ComponentType<P> | undefined>): LazyChunk<P> {
  let ready: ComponentType<P> | null = null;
  const fresh = (): LazyExoticComponent<ComponentType<P>> =>
    lazy(async () => {
      let loaded: ComponentType<P> | undefined;
      try {
        loaded = await load();
      } catch (error) {
        throw new ChunkLoadError(error);
      }
      // Vite resolves a failed import to nothing once a reload is under way.
      if (!loaded) throw new ChunkLoadError(undefined);
      ready = loaded;
      return { default: loaded };
    });
  let pending = fresh();
  // biome-ignore lint/correctness/noComponentHookFactories: one component per loader, made once at module load, so its identity never changes between renders.
  function Chunk(props: P) {
    return createElement((ready ?? pending) as unknown as ComponentType<object>, props as object);
  }
  return {
    Component: Chunk,
    reset: () => {
      if (!ready) pending = fresh();
    },
  };
}
