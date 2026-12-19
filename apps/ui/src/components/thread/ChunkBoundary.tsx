import { Component, type ErrorInfo, type ReactNode } from "react";

import { ChunkLoadError } from "./lazyChunk";

/*
 * Parts of the thread view whose code loads on first use (math, a question's
 * fields, a plan; ADR-114) are not screens: when their chunk does not arrive
 * (offline, or a second deploy inside the stale-chunk reload window) the
 * thread must still draw, and a pending approval must still be answerable.
 * Each such part has a plain fallback, and Retry imports again without
 * reloading the page.
 */

type Props = {
  /** Forgets the failed import so the next render (Retry, or another mount) tries again. */
  reset: () => void;
  /** What stands in for the part; `retry` imports again. */
  fallback: (retry: () => void) => ReactNode;
  children: ReactNode;
};
type State = { error: Error | null };

/**
 * Catches a thread part whose code did not load (a `lazyChunk` rejection) and
 * shows its plain fallback. Any other error is not this boundary's.
 */
export class ChunkBoundary extends Component<Props, State> {
  override state: State = { error: null };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    if (!(error instanceof ChunkLoadError)) return;
    // Forget the rejected import at once, so the next mount tries afresh.
    this.props.reset();
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("A thread part's code did not load", error, info.componentStack);
  }

  private readonly retry = () => {
    this.props.reset();
    this.setState({ error: null });
  };

  override render(): ReactNode {
    const { error } = this.state;
    // Anything but a missing chunk goes on to the boundary above.
    if (error && !(error instanceof ChunkLoadError)) throw error;
    return error ? this.props.fallback(this.retry) : this.props.children;
  }
}

type BlockProps = {
  /** The block's source; a new text (the stream grew, or an edit) tries again. */
  text: string;
  children: ReactNode;
};
type BlockState = { failed: boolean; text: string };

/**
 * Keeps a render error inside one block of a message. Markdown, math and
 * highlighting parse untrusted, streaming text; a parser edge case shows that
 * block as its plain source instead of taking the whole thread down (where
 * Retry would draw the same message and fail again).
 */
export class BlockBoundary extends Component<BlockProps, BlockState> {
  override state: BlockState = { failed: false, text: this.props.text };

  static getDerivedStateFromError(): Partial<BlockState> {
    return { failed: true };
  }

  static getDerivedStateFromProps(
    props: BlockProps,
    state: BlockState,
  ): Partial<BlockState> | null {
    return props.text === state.text ? null : { failed: false, text: props.text };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    // i18n-ignore-next-line: a developer log, not shown to the person
    console.error("A message block failed to draw; showing its text", error, info.componentStack);
  }

  override render(): ReactNode {
    if (!this.state.failed) return this.props.children;
    return (
      <p data-block-fallback style={{ whiteSpace: "pre-wrap" }}>
        {this.props.text}
      </p>
    );
  }
}
