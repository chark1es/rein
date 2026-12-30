import { useState } from "react";
import { mayNotRead } from "@/features/forge/pageMemory";

type Page<C> = { comments: C[]; next: string | null };

/**
 * The pages of one issue's comments through reads of the issue: an edit that
 * was refused, or saved in another pane, reads it again. That read goes as
 * deep as the pages on screen, and a page asked for before it is dropped, since
 * its place in the comments is the old one's.
 */
export class CommentPages {
  private round = 0;
  private depth = 1;

  /** The issue is read again from `first` on, as deep as it was. */
  async reread<C>(
    first: Promise<Page<C>>,
    read: (cursor: string) => Promise<Page<C>>,
  ): Promise<Page<C>> {
    this.round += 1;
    const { round, depth } = this;
    let { comments, next } = await first;
    try {
      for (let page = 1; next !== null && page < depth && round === this.round; page += 1) {
        const more = await read(next);
        comments = joined(comments, more.comments);
        next = more.next;
      }
    } catch (cause) {
      // Access is gone, so it is for the pages before it, too.
      if (mayNotRead(cause)) throw cause;
      // The pages before it are good: Load more asks for this one again.
    }
    return { comments, next };
  }

  /** The pane goes, or reads another way: nothing more is asked for what is on its way. */
  stop(): void {
    this.round += 1;
  }

  /**
   * Reads one more page; `take` gets it unless the issue is read again by then. A refusal
   * is heard in any case: that other read can fail in passing, and leave the text there.
   */
  async more<T>(
    read: () => Promise<T>,
    take: (page: T) => void,
    isRefused: (cause: unknown) => boolean = mayNotRead,
  ): Promise<void> {
    const { round } = this;
    this.depth += 1;
    try {
      const page = await read();
      if (round === this.round) take(page);
    } catch (cause) {
      // A read of the whole issue that began since goes this deep itself.
      if (round !== this.round && !isRefused(cause)) return;
      this.depth -= 1;
      throw cause;
    }
  }
}

/** One for as long as the issue's pane is open. */
export function useCommentPages(): CommentPages {
  return useState(() => new CommentPages())[0];
}

const idOf = (comment: object) =>
  "comment_id" in comment ? comment.comment_id : "id" in comment ? comment.id : comment;

/** `after` behind `before`; one posted here is there already when its page comes. */
export function joined<C>(before: C[], after: readonly C[]): C[] {
  const seen = new Set(before.map((each) => idOf(each as object)));
  return [...before, ...after.filter((each) => !seen.has(idOf(each as object)))];
}
